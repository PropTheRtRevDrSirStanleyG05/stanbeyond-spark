//! STANBEYOND Spark — asset-streaming crate (open-world item 55)
//!
//! Texture / mesh streaming (virtual textures, mip streaming) +
//! async shader compilation, as pure data + state machines.
//! Nothing here ever stalls a frame: new art streams in under
//! a per-frame budget, and shaders compile in the background
//! behind a placeholder.
//!
//! * [`VirtualTexture`] / [`TexturePage`] — texture pages, mip
//!   levels, per-page residency states
//!   ([`Residency::Resident`] / `Loading` / `Evicted`), page
//!   priority by screen coverage as a pure function
//!   ([`page_priority`]). Visible, big-on-screen, high-detail
//!   pages stream first.
//! * [`StreamingScheduler`] — mip-streaming scheduler on the
//!   same per-frame time-budget pattern as world streaming.
//!   The budget is enforced headlessly with a fake loader in
//!   tests: each page load costs a declared number of work
//!   units, and the scheduler stops when the budget is spent,
//!   deferring the rest to the next frame.
//! * [`ShaderCompiler`] — async-shader-compilation model: jobs
//!   queued in the background, state machine
//!   [`ShaderState::Queued`] -> `Compiling` -> `Ready` /
//!   `Failed`. The frame never waits: [`ShaderCompiler::shader`]
//!   is a poll that returns the ready shader or the fallback
//!   placeholder immediately. A failed compile falls back to
//!   the placeholder and stays failed (no retry storm). Jobs
//!   queued with WGSL source
//!   ([`ShaderCompiler::queue_with_source`]) compile **for
//!   real** on a background worker thread
//!   ([`ShaderCompiler::start_background_worker`]): the worker
//!   owns a headless wgpu device and creates a real shader
//!   module + render pipeline per job; [`ShaderCompiler::poll`]
//!   harvests the results. Jobs without source keep the
//!   scripted step path (deterministic, headless, no GPU).
//!
//! No GPU work here on the frame thread: the renderer owns the
//! real texture upload; this crate owns the decisions (what to
//! load next, what to draw meanwhile) plus the background
//! compile worker. See `README.md` for the seam.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use thiserror::Error;

/// Errors from the streaming models.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum StreamingError {
    #[error("page id {0} is not part of this virtual texture")]
    UnknownPage(u32),
    #[error("page {0} is already queued for loading")]
    AlreadyQueued(u32),
    #[error("multiple texture-scoped requests require run_frame_with_request")]
    TextureIdentityRequired,
    #[error("per-frame budget must be > 0 work units, got {0}")]
    BadBudget(u32),
    #[error("shader job id {0} is unknown")]
    UnknownShader(u32),
    #[error("shader job {0} already exists")]
    DuplicateShader(u32),
}

// ---------------------------------------------------------------- pages

/// Where a texture page lives right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Residency {
    /// In GPU memory, drawable.
    Resident,
    /// Upload in flight (requested, not yet usable).
    Loading,
    /// Not in GPU memory; needs a load before it can draw at
    /// this mip. The renderer falls back to a coarser resident
    /// mip meanwhile (or the placeholder, if none is resident).
    Evicted,
}

/// One page of a virtual texture: a fixed tile (e.g. 128x128
/// texels) at one mip level.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TexturePage {
    /// Stable page id within its texture.
    pub id: u32,
    /// Mip level: 0 = full resolution, higher = coarser.
    pub mip_level: u32,
    /// Current residency.
    pub residency: Residency,
    /// Fraction of the screen this page covers right now
    /// (0.0 = off-screen, 1.0 = full screen). Supplied by the
    /// renderer per frame from the camera + UV coverage.
    #[serde(default)]
    pub screen_coverage: f32,
    /// Whether the page is visible this frame at all.
    #[serde(default)]
    pub visible: bool,
    /// Frame counter when this page was last used (for
    /// eviction: least-recently-used goes first).
    #[serde(default)]
    pub last_used_frame: u64,
    /// Work units loading this page costs (proportional to its
    /// texel count: mip 0 costs the most). The scheduler's
    /// per-frame budget is spent in these units.
    #[serde(default = "default_load_cost")]
    pub load_cost: u32,
}

fn default_load_cost() -> u32 {
    4
}

impl TexturePage {
    pub fn new(id: u32, mip_level: u32) -> Self {
        Self {
            id,
            mip_level,
            residency: Residency::Evicted,
            screen_coverage: 0.0,
            visible: false,
            last_used_frame: 0,
            load_cost: (4u32 >> mip_level.min(2)).max(1),
        }
    }
}

/// Priority of one page, higher = stream first.
///
/// `priority = visibility * (coverage + detail)` where
/// visibility is 1 for visible pages and 0 otherwise, coverage
/// is the screen fraction, and detail rewards fine mips
/// (`1 / (mip + 1)`: mip 0 counts double vs mip 1, and so on).
/// An invisible page always scores 0 — it is never streamed
/// ahead of a visible one, however big it was last frame.
/// Pure function of the page's current fields.
pub fn page_priority(page: &TexturePage) -> f32 {
    if !page.visible {
        return 0.0;
    }
    // Coverage comes from public, serializable page data. NaN
    // propagates through `clamp` and makes priority comparisons
    // unordered, so treat any non-finite value as no coverage.
    let coverage = if page.screen_coverage.is_finite() {
        page.screen_coverage.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let detail = 1.0 / (page.mip_level as f32 + 1.0);
    coverage + detail
}

/// A virtual texture: the full mip chain, paged. Only the
/// pages the camera can see need to be resident; the rest stay
/// evicted until they matter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VirtualTexture {
    /// Asset id, e.g. `"terrain_albedo"`.
    pub id: String,
    /// Page size in texels (square, e.g. 128).
    pub page_size: u32,
    /// Number of mip levels in the chain.
    pub mip_levels: u32,
    /// All pages, any order. Looked up by id.
    pub pages: Vec<TexturePage>,
}

impl VirtualTexture {
    /// Build a texture with `pages_per_mip[mip]` pages per mip
    /// level, all starting Evicted. Page ids are assigned in
    /// order: mip 0 pages first, then mip 1, and so on.
    pub fn new(id: impl Into<String>, page_size: u32, pages_per_mip: &[u32]) -> Self {
        let mut pages = Vec::new();
        let mut next_id = 0u32;
        for (mip, &count) in pages_per_mip.iter().enumerate() {
            for _ in 0..count {
                pages.push(TexturePage::new(next_id, mip as u32));
                next_id += 1;
            }
        }
        Self {
            id: id.into(),
            page_size,
            mip_levels: pages_per_mip.len() as u32,
            pages,
        }
    }

    pub fn page(&self, id: u32) -> Option<&TexturePage> {
        self.pages.iter().find(|p| p.id == id)
    }

    pub fn page_mut(&mut self, id: u32) -> Option<&mut TexturePage> {
        self.pages.iter_mut().find(|p| p.id == id)
    }

    /// Page ids ordered by streaming priority, highest first.
    /// Ties break by lower page id so the order is stable and
    /// deterministic. Resident pages are excluded: they need
    /// no streaming. Loading pages are excluded too: they are
    /// already in flight.
    pub fn prioritized_load_order(&self) -> Vec<u32> {
        let mut evicted: Vec<&TexturePage> = self
            .pages
            .iter()
            .filter(|p| p.residency == Residency::Evicted)
            .collect();
        evicted.sort_by(|a, b| {
            page_priority(b)
                .partial_cmp(&page_priority(a))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.id.cmp(&b.id))
        });
        evicted.into_iter().map(|p| p.id).collect()
    }

    /// Eviction order: resident pages, lowest priority first
    /// (least-recently-used breaks ties). The renderer evicts
    /// from the front of this list when it needs room.
    pub fn eviction_order(&self) -> Vec<u32> {
        let mut resident: Vec<&TexturePage> = self
            .pages
            .iter()
            .filter(|p| p.residency == Residency::Resident)
            .collect();
        resident.sort_by(|a, b| {
            page_priority(a)
                .partial_cmp(&page_priority(b))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.last_used_frame.cmp(&b.last_used_frame))
                .then(a.id.cmp(&b.id))
        });
        resident.into_iter().map(|p| p.id).collect()
    }

    /// How many pages are resident right now.
    pub fn resident_count(&self) -> usize {
        self.pages
            .iter()
            .filter(|p| p.residency == Residency::Resident)
            .count()
    }
}

// ---------------------------------------------------------------- scheduler

/// One load request in the scheduler's queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadRequest {
    /// Asset id for texture pages; `None` for generic requests queued
    /// through [`StreamingScheduler::request`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub texture_id: Option<String>,
    pub page_id: u32,
    /// Work units this load costs (copied from the page at
    /// queue time so the budget math stays stable).
    pub cost: u32,
}

/// Mip-streaming scheduler: a priority queue drained under a
/// per-frame work budget — the same pattern as world
/// streaming, so a huge texture can never hitch a frame.
///
/// Use [`StreamingScheduler::run_frame_with_request`] when the queue
/// contains pages from multiple textures, so the loader receives the
/// asset id as well as the page id.
#[derive(Debug, Default)]
pub struct StreamingScheduler {
    queue: VecDeque<LoadRequest>,
    /// Work units spent in the most recent [`StreamingScheduler::run_frame`].
    pub last_frame_spent: u32,
    /// Pages finished in the most recent frame.
    pub last_frame_completed: u32,
    /// Pages deferred (still queued) after the most recent frame.
    pub last_frame_deferred: usize,
}

impl StreamingScheduler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Queue a page for loading. Duplicate requests are
    /// refused: the page is already on its way.
    pub fn request(&mut self, page_id: u32, cost: u32) -> Result<(), StreamingError> {
        if self
            .queue
            .iter()
            .any(|r| r.texture_id.is_none() && r.page_id == page_id)
        {
            return Err(StreamingError::AlreadyQueued(page_id));
        }
        self.queue.push_back(LoadRequest {
            texture_id: None,
            page_id,
            cost: cost.max(1),
        });
        Ok(())
    }

    /// Queue one page of a named texture. Page ids are local to a
    /// texture, so requests from different texture ids remain distinct.
    pub fn request_for_texture(
        &mut self,
        texture_id: &str,
        page_id: u32,
        cost: u32,
    ) -> Result<(), StreamingError> {
        if self.queue.iter().any(|request| {
            request.texture_id.as_deref() == Some(texture_id) && request.page_id == page_id
        }) {
            return Err(StreamingError::AlreadyQueued(page_id));
        }
        self.queue.push_back(LoadRequest {
            texture_id: Some(texture_id.to_string()),
            page_id,
            cost: cost.max(1),
        });
        Ok(())
    }

    /// Refresh the queued pages of `texture` that need loading, in
    /// current priority order (highest first). Existing requests for
    /// this texture are reordered and repriced; pages no longer Evicted
    /// are removed. Requests for other textures keep their relative order.
    pub fn request_texture(&mut self, texture: &VirtualTexture) {
        let refreshed: Vec<LoadRequest> = texture
            .prioritized_load_order()
            .into_iter()
            .filter_map(|id| {
                texture.page(id).map(|page| LoadRequest {
                    texture_id: Some(texture.id.clone()),
                    page_id: id,
                    cost: page.load_cost.max(1),
                })
            })
            .collect();

        let mut retained = VecDeque::with_capacity(self.queue.len() + refreshed.len());
        let mut insertion_index = None;
        while let Some(request) = self.queue.pop_front() {
            if request.texture_id.as_deref() == Some(texture.id.as_str()) {
                insertion_index.get_or_insert(retained.len());
            } else {
                retained.push_back(request);
            }
        }
        let insertion_index = insertion_index.unwrap_or(retained.len());
        for (offset, request) in refreshed.into_iter().enumerate() {
            retained.insert(insertion_index + offset, request);
        }
        self.queue = retained;
    }

    pub fn queued_count(&self) -> usize {
        self.queue.len()
    }

    pub fn queued_ids(&self) -> Vec<u32> {
        self.queue.iter().map(|r| r.page_id).collect()
    }

    /// Queued requests with their texture identity and work cost.
    pub fn queued_requests(&self) -> Vec<LoadRequest> {
        self.queue.iter().cloned().collect()
    }

    /// Drain the queue for one frame under `budget_units` of
    /// work. `loader` is called once per attempted page, in
    /// queue order, until the budget is spent or the queue is
    /// empty. Returns the ids that completed this frame.
    ///
    /// Budget rule: a page is only *started* when its full
    /// cost fits in the remaining budget — a load is never
    /// half-started inside a frame. If the front page does not
    /// fit, the frame stops (later, cheaper pages are NOT
    /// skipped ahead: queue order is priority order, and
    /// jumping the queue would starve high-priority pages).
    /// Everything not attempted stays queued for next frame.
    pub fn run_frame(
        &mut self,
        budget_units: u32,
        loader: &mut dyn FnMut(u32) -> bool,
    ) -> Result<Vec<u32>, StreamingError> {
        if budget_units == 0 {
            return Err(StreamingError::BadBudget(0));
        }
        let mut texture_id = None;
        let mut has_unscoped_request = false;
        for request in &self.queue {
            match request.texture_id.as_deref() {
                Some(id) if texture_id.is_none() => texture_id = Some(id),
                Some(id) if texture_id != Some(id) => {
                    return Err(StreamingError::TextureIdentityRequired);
                }
                None => has_unscoped_request = true,
                _ => {}
            }
        }
        if texture_id.is_some() && has_unscoped_request {
            return Err(StreamingError::TextureIdentityRequired);
        }
        let mut page_loader = |request: &LoadRequest| loader(request.page_id);
        self.run_frame_with_request(budget_units, &mut page_loader)
            .map(|completed| {
                completed
                    .into_iter()
                    .map(|request| request.page_id)
                    .collect()
            })
    }

    /// Drain the queue with full request identity. The loader receives a
    /// reference to each request, including `texture_id`, so one scheduler
    /// can safely serve several textures whose pages share local ids.
    /// A `false` result stays queued for the next frame; its cost is still
    /// charged for the current attempt.
    /// If the loader panics, its current request is restored to the front
    /// of the queue and the panic resumes.
    pub fn run_frame_with_request(
        &mut self,
        budget_units: u32,
        loader: &mut dyn FnMut(&LoadRequest) -> bool,
    ) -> Result<Vec<LoadRequest>, StreamingError> {
        if budget_units == 0 {
            return Err(StreamingError::BadBudget(0));
        }
        let mut spent = 0u32;
        let mut completed = Vec::new();
        // Visit only requests that were queued at frame start. An
        // unfinished request is put back at the tail for the next frame.
        let mut remaining = self.queue.len();
        while remaining > 0 {
            let Some(req) = self.queue.front().cloned() else {
                break;
            };
            if req.cost > budget_units - spent {
                break;
            }
            self.queue.pop_front();
            remaining -= 1;
            spent += req.cost;
            let loaded =
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| loader(&req))) {
                    Ok(loaded) => loaded,
                    Err(payload) => {
                        self.queue.push_front(req);
                        self.last_frame_spent = spent;
                        self.last_frame_completed = completed.len() as u32;
                        self.last_frame_deferred = self.queue.len();
                        std::panic::resume_unwind(payload);
                    }
                };
            if loaded {
                completed.push(req);
            } else {
                self.queue.push_back(req);
            }
        }
        self.last_frame_spent = spent;
        self.last_frame_completed = completed.len() as u32;
        self.last_frame_deferred = self.queue.len();
        Ok(completed)
    }

    /// The same budget expressed as a wall-clock duration, for
    /// the renderer: a frame budget of e.g. 2 ms at a measured
    /// `units_per_ms` throughput. Pure conversion, no timing
    /// inside the scheduler — the headless budget above is
    /// what tests enforce. For a throughput measured from real
    /// loads instead of a guessed constant, see
    /// [`BudgetCalibrator::budget_units_for`].
    pub fn budget_units_for(duration: Duration, units_per_ms: u32) -> u32 {
        let ms = duration.as_secs_f64() * 1000.0;
        (ms * units_per_ms as f64).max(1.0) as u32
    }

    /// Drain one frame like [`run_frame_with_request`](Self::run_frame_with_request),
    /// timing each real loader call into `calibrator` so the next
    /// frame's budget can be calibrated from measured throughput
    /// (see [`BudgetCalibrator`]). Timing never changes
    /// scheduling: the loader still decides success, the budget
    /// still gates starts, and a failed load is still retried
    /// next frame.
    pub fn run_frame_measured(
        &mut self,
        budget_units: u32,
        loader: &mut dyn FnMut(&LoadRequest) -> bool,
        calibrator: &mut BudgetCalibrator,
    ) -> Result<Vec<LoadRequest>, StreamingError> {
        let mut timed =
            |request: &LoadRequest| calibrator.measure(request.cost, || loader(request));
        self.run_frame_with_request(budget_units, &mut timed)
    }
}

/// Measured page-load throughput, for calibrating the per-frame
/// budget from real loads instead of a guessed `units_per_ms`
/// constant.
///
/// `budget_units_for` used to take `units_per_ms` as an unmeasured
/// input parameter — nothing in the workspace ever measured it. A
/// `BudgetCalibrator` times actual loader calls (disk read, decode,
/// upload — whatever the caller's loader really does) and reports
/// total work units over total wall time. Feed it through
/// [`StreamingScheduler::run_frame_measured`] every frame and the
/// budget tracks the machine it runs on: fast storage streams
/// more per frame, slow storage less, with no hand-tuned constant.
#[derive(Debug, Default)]
pub struct BudgetCalibrator {
    total_units: u64,
    total_elapsed: Duration,
    samples: u64,
}

impl BudgetCalibrator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Time one load of `units` work units and record it. Returns
    /// the loader's result. The loader should be the real load — a
    /// fake loader measures the fake, and the budget follows it.
    pub fn measure<R>(&mut self, units: u32, load: impl FnOnce() -> R) -> R {
        let start = Instant::now();
        let out = load();
        self.record(units, start.elapsed());
        out
    }

    /// Record one timed load directly (when the caller timed it).
    pub fn record(&mut self, units: u32, elapsed: Duration) {
        self.total_units += u64::from(units);
        self.total_elapsed += elapsed;
        self.samples += 1;
    }

    /// How many loads have been timed.
    pub fn samples(&self) -> u64 {
        self.samples
    }

    /// Measured throughput in work units per millisecond (total
    /// units / total wall time, so one slow load counts exactly as
    /// much as it cost). 0.0 until the first sample lands.
    pub fn units_per_ms(&self) -> f64 {
        if self.total_elapsed.is_zero() || self.total_units == 0 {
            0.0
        } else {
            self.total_units as f64 / self.total_elapsed.as_secs_f64() / 1000.0
        }
    }

    /// Per-frame budget for `duration` at the measured throughput —
    /// the calibrated form of
    /// [`StreamingScheduler::budget_units_for`]. At least 1 unit;
    /// 1 while nothing has been measured yet, so a cold scheduler
    /// still makes progress.
    pub fn budget_units_for(&self, duration: Duration) -> u32 {
        let ms = duration.as_secs_f64() * 1000.0;
        (ms * self.units_per_ms()).max(1.0) as u32
    }
}

// ---------------------------------------------------------------- shaders

/// State of one async shader compile job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShaderState {
    /// Waiting for a compile slot.
    Queued,
    /// Compile in flight (on the background thread in the
    /// real renderer; simulated by [`ShaderCompiler::poll`]
    /// steps here).
    Compiling,
    /// Compiled and usable.
    Ready,
    /// Compilation failed. The placeholder is used instead,
    /// permanently — no automatic retry.
    Failed,
}

/// What the renderer draws with while a shader is not ready.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaceholderShader {
    /// Human-readable id, e.g. `"placeholder_unlit_magenta"`.
    pub id: String,
    /// The placeholder is deliberately obvious (magenta) so a
    /// missing shader is visible in-game instead of silently
    /// wrong.
    pub description: String,
}

impl Default for PlaceholderShader {
    fn default() -> Self {
        Self {
            id: "placeholder_unlit_magenta".to_string(),
            description: "Unlit magenta fallback: drawn whenever a real shader is not Ready"
                .to_string(),
        }
    }
}

/// One shader compile job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShaderJob {
    pub id: u32,
    /// Shader name, e.g. `"pbr_lit"`.
    pub name: String,
    /// Source ref (path or embedded key) the background
    /// compiler reads.
    pub source_ref: String,
    pub state: ShaderState,
    /// How many [`ShaderCompiler::poll`] steps this job still
    /// needs before it resolves. Decremented per poll while
    /// Compiling; the job resolves when it hits 0. Lets tests
    /// (and the renderer) model slow compiles without any
    /// real waiting. Jobs dispatched to the background worker
    /// resolve via the worker's outcome instead — this counter
    /// is not ticked for them.
    pub steps_remaining: u32,
    /// WGSL source text for this job, when the caller supplied it
    /// (see [`ShaderCompiler::queue_with_source`]). A job with
    /// source compiles **for real** on the background worker when
    /// one is running ([`ShaderCompiler::start_background_worker`]);
    /// a job without source follows the scripted step path.
    /// `None` for jobs queued with [`ShaderCompiler::queue`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// True once the background worker resolved this job (Ready or
    /// Failed). False for scripted-path jobs. Provenance, not input:
    /// it records that a real wgpu compile ran on the worker thread.
    #[serde(default, skip_serializing_if = "is_false")]
    pub compiled_by_worker: bool,
    /// Whether this job's compile is scripted to fail (test /
    /// fault-injection hook; the real renderer sets this from
    /// the actual compile result instead).
    #[serde(default)]
    pub will_fail: bool,
    /// Error message recorded on failure, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// The shader the renderer should use for a job right now:
/// either the real compiled shader or the placeholder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShaderRef {
    /// The real shader, ready to bind.
    Ready { job_id: u32, name: String },
    /// Fallback: draw with the placeholder until the job is Ready.
    Placeholder(PlaceholderShader),
}

/// What the background worker reports back for one job.
#[derive(Debug, Clone)]
enum CompileOutcome {
    Ready,
    Failed(String),
}

/// One compile request sent to the background worker thread.
#[derive(Debug, Clone)]
struct CompileRequest {
    id: u32,
    name: String,
    source: String,
}

/// The background worker's end of the channel: the sender the main
/// thread dispatches through, the shared outcomes map the worker
/// posts into, and the worker thread itself. Dropping the handle
/// drops the sender, which ends the worker's receive loop and lets
/// the thread exit on its own (it is never joined: the frame thread
/// must never wait on a compile).
struct WorkerHandle {
    tx: mpsc::Sender<CompileRequest>,
    outcomes: Arc<Mutex<HashMap<u32, CompileOutcome>>>,
    thread_id: Arc<Mutex<Option<std::thread::ThreadId>>>,
    _thread: JoinHandle<()>,
}

impl std::fmt::Debug for WorkerHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerHandle")
            .field("outcomes", &self.outcomes.lock().unwrap().len())
            .field("thread_id", &self.thread_id.lock().unwrap())
            .finish_non_exhaustive()
    }
}

/// Async shader compilation: jobs queue in the background and
/// resolve over successive [`ShaderCompiler::poll`] calls. The
/// main thread NEVER waits: [`ShaderCompiler::shader`] is a
/// plain poll (no lock, no join, no sleep) that returns the
/// ready shader or the placeholder immediately.
///
/// Two compile paths, one state machine:
///
/// * **Scripted path** (jobs queued with [`ShaderCompiler::queue`],
///   or any job while no worker is running): `poll()` ticks
///   `steps_remaining` down and resolves the job — deterministic,
///   headless, no GPU. This is the path the original tests prove.
/// * **Worker path** (jobs queued with
///   [`ShaderCompiler::queue_with_source`] while a worker is
///   running): `poll()` hands the job to the background thread,
///   which creates a real wgpu shader module + render pipeline
///   from the WGSL source on a headless device and posts the
///   outcome; a later `poll()` harvests it into Ready / Failed.
///   `will_fail` jobs never go to the worker — they are
///   fault-injection, and stay on the scripted path.
#[derive(Debug)]
pub struct ShaderCompiler {
    jobs: Vec<ShaderJob>,
    placeholder: PlaceholderShader,
    /// How many jobs may be Compiling at once (compile slots).
    pub max_concurrent: usize,
    /// Background worker, when [`ShaderCompiler::start_background_worker`]
    /// has been called. `None` = scripted path only.
    worker: Option<WorkerHandle>,
    /// Ids currently dispatched to the worker (Compiling, but not
    /// ticked by the scripted path — they resolve via outcomes).
    worker_jobs: HashSet<u32>,
}

impl ShaderCompiler {
    pub fn new(max_concurrent: usize) -> Self {
        Self {
            jobs: Vec::new(),
            placeholder: PlaceholderShader::default(),
            max_concurrent: max_concurrent.max(1),
            worker: None,
            worker_jobs: HashSet::new(),
        }
    }

    pub fn placeholder(&self) -> &PlaceholderShader {
        &self.placeholder
    }

    /// Start the background compile worker: one real thread that
    /// brings up a headless wgpu device (fallback adapter, no
    /// window) and compiles jobs queued with WGSL source for real.
    /// Returns `true` when the thread was started, `false` when a
    /// worker is already running (a second call is a no-op). The
    /// worker exits on its own when this compiler is dropped.
    /// Spawning the thread is the only work done here — device
    /// bring-up happens on the worker thread, so this never blocks
    /// the frame.
    pub fn start_background_worker(&mut self) -> bool {
        if self.worker.is_some() {
            return false;
        }
        let (tx, rx) = mpsc::channel::<CompileRequest>();
        let outcomes: Arc<Mutex<HashMap<u32, CompileOutcome>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let outcomes_worker = Arc::clone(&outcomes);
        let thread_id: Arc<Mutex<Option<std::thread::ThreadId>>> =
            Arc::new(Mutex::new(None));
        let thread_id_worker = Arc::clone(&thread_id);
        let thread = std::thread::Builder::new()
            .name("asset-streaming-shader-worker".to_string())
            .spawn(move || shader_worker_main(rx, outcomes_worker, thread_id_worker));
        match thread {
            Ok(handle) => {
                self.worker = Some(WorkerHandle {
                    tx,
                    outcomes,
                    thread_id,
                    _thread: handle,
                });
                true
            }
            Err(_) => false,
        }
    }

    /// True while a background worker is attached.
    pub fn worker_running(&self) -> bool {
        self.worker.is_some()
    }

    /// The worker thread's id, once it has started (`None` before
    /// the thread records itself). Tests use this to prove the
    /// compile ran on the worker thread, not the frame thread.
    pub fn worker_thread_id(&self) -> Option<std::thread::ThreadId> {
        self.worker
            .as_ref()
            .and_then(|w| *w.thread_id.lock().unwrap())
    }

    /// Queue a new compile job. `steps` is how many polls the
    /// compile takes (1 = fast shader, more = slow one).
    /// `will_fail` scripts a failure (fault injection / tests).
    /// The job has no WGSL source, so it always follows the
    /// scripted step path — use [`ShaderCompiler::queue_with_source`]
    /// for a real background compile.
    pub fn queue(
        &mut self,
        id: u32,
        name: impl Into<String>,
        source_ref: impl Into<String>,
        steps: u32,
        will_fail: bool,
    ) -> Result<(), StreamingError> {
        self.queue_inner(id, name, source_ref, None, steps, will_fail)
    }

    /// Queue a new compile job **with its WGSL source text**. When
    /// a background worker is running, `poll()` dispatches the job
    /// to it and the worker compiles the source for real (shader
    /// module + render pipeline on its headless wgpu device); the
    /// job resolves Ready only if the real compile succeeds, Failed
    /// with the wgpu validation message otherwise. Without a worker
    /// the job follows the scripted step path like [`queue`](Self::queue).
    /// The source must define the entry points the worker builds a
    /// pipeline from: `vs_main` (vertex) and `fs_main` (fragment).
    /// `steps` is the scripted-path fallback length (and the
    /// no-worker length).
    pub fn queue_with_source(
        &mut self,
        id: u32,
        name: impl Into<String>,
        source_ref: impl Into<String>,
        wgsl_source: impl Into<String>,
        steps: u32,
        will_fail: bool,
    ) -> Result<(), StreamingError> {
        self.queue_inner(
            id,
            name,
            source_ref,
            Some(wgsl_source.into()),
            steps,
            will_fail,
        )
    }

    fn queue_inner(
        &mut self,
        id: u32,
        name: impl Into<String>,
        source_ref: impl Into<String>,
        source: Option<String>,
        steps: u32,
        will_fail: bool,
    ) -> Result<(), StreamingError> {
        if self.jobs.iter().any(|j| j.id == id) {
            return Err(StreamingError::DuplicateShader(id));
        }
        self.jobs.push(ShaderJob {
            id,
            name: name.into(),
            source_ref: source_ref.into(),
            state: ShaderState::Queued,
            steps_remaining: steps.max(1),
            source,
            compiled_by_worker: false,
            will_fail,
            error: None,
        });
        Ok(())
    }

    pub fn job(&self, id: u32) -> Option<&ShaderJob> {
        self.jobs.iter().find(|j| j.id == id)
    }

    pub fn state(&self, id: u32) -> Option<ShaderState> {
        self.job(id).map(|j| j.state)
    }

    /// Advance the background work by one step. This is the
    /// ONLY place jobs change state, and it never blocks:
    /// it harvests finished worker outcomes into Ready / Failed,
    /// starts queued jobs up to the slot limit (dispatching
    /// source-carrying jobs to the worker when one is running),
    /// and ticks each scripted compiling job by one step,
    /// resolving the ones that hit zero. Call once per frame from
    /// the main thread; the real compile happens on the worker
    /// thread, never here.
    pub fn poll(&mut self) {
        // Harvest worker outcomes first.
        if let Some(outcomes) = self.worker.as_ref().map(|w| Arc::clone(&w.outcomes)) {
            let done: Vec<(u32, CompileOutcome)> = {
                let mut guard = outcomes.lock().unwrap();
                let done: Vec<(u32, CompileOutcome)> = guard
                    .iter()
                    .map(|(id, outcome)| (*id, outcome.clone()))
                    .collect();
                for (id, _) in &done {
                    guard.remove(id);
                }
                done
            };
            for (id, outcome) in done {
                self.worker_jobs.remove(&id);
                if let Some(job) = self
                    .jobs
                    .iter_mut()
                    .find(|j| j.id == id && j.state == ShaderState::Compiling)
                {
                    job.compiled_by_worker = true;
                    match outcome {
                        CompileOutcome::Ready => job.state = ShaderState::Ready,
                        CompileOutcome::Failed(message) => {
                            job.state = ShaderState::Failed;
                            job.error = Some(message);
                        }
                    }
                }
            }
        }
        // Start queued jobs into free slots, in queue order.
        let compiling = self
            .jobs
            .iter()
            .filter(|j| j.state == ShaderState::Compiling)
            .count();
        let mut free = self.max_concurrent.saturating_sub(compiling);
        for job in self.jobs.iter_mut() {
            if free == 0 {
                break;
            }
            if job.state == ShaderState::Queued {
                // A source-carrying job goes to the worker when one
                // is running (unless it is fault-injected, which
                // stays scripted). Everything else is scripted.
                let to_worker = !job.will_fail
                    && job.source.is_some()
                    && self.worker.is_some();
                if to_worker {
                    let request = CompileRequest {
                        id: job.id,
                        name: job.name.clone(),
                        source: job.source.clone().unwrap_or_default(),
                    };
                    // The borrow of `self.worker` and the mutable
                    // borrow of `self.jobs` are disjoint fields.
                    let sent = self
                        .worker
                        .as_ref()
                        .map(|w| w.tx.send(request).is_ok())
                        .unwrap_or(false);
                    if sent {
                        self.worker_jobs.insert(job.id);
                    }
                    // If the send failed the worker thread is gone:
                    // the job still starts Compiling and the
                    // scripted tick below resolves it, so a dead
                    // worker degrades to the scripted path instead
                    // of stalling the frame.
                    job.state = ShaderState::Compiling;
                } else {
                    job.state = ShaderState::Compiling;
                }
                free -= 1;
            }
        }
        // Tick scripted compiling jobs (worker jobs resolve via
        // outcomes and are skipped here).
        for job in self.jobs.iter_mut() {
            if job.state == ShaderState::Compiling && !self.worker_jobs.contains(&job.id) {
                job.steps_remaining = job.steps_remaining.saturating_sub(1);
                if job.steps_remaining == 0 {
                    if job.will_fail {
                        job.state = ShaderState::Failed;
                        job.error = Some(format!(
                            "shader '{}' failed to compile (source: {})",
                            job.name, job.source_ref
                        ));
                    } else {
                        job.state = ShaderState::Ready;
                    }
                }
            }
        }
    }

    /// What to draw with right now. A poll, not a block: it
    /// reads the job's current state and returns immediately —
    /// Ready, or the placeholder while Queued / Compiling /
    /// Failed. Unknown ids also get the placeholder (the
    /// renderer must never stall on a shader it never queued).
    pub fn shader(&self, id: u32) -> ShaderRef {
        match self.job(id) {
            Some(job) if job.state == ShaderState::Ready => ShaderRef::Ready {
                job_id: job.id,
                name: job.name.clone(),
            },
            _ => ShaderRef::Placeholder(self.placeholder.clone()),
        }
    }

    /// How many jobs are in each state.
    pub fn counts(&self) -> (usize, usize, usize, usize) {
        let (mut q, mut c, mut r, mut f) = (0, 0, 0, 0);
        for job in &self.jobs {
            match job.state {
                ShaderState::Queued => q += 1,
                ShaderState::Compiling => c += 1,
                ShaderState::Ready => r += 1,
                ShaderState::Failed => f += 1,
            }
        }
        (q, c, r, f)
    }
}

// ---------------------------------------------------------------- worker
//
// The background compile worker: a real thread doing real wgpu work.
// It owns a headless wgpu device (fallback adapter, no window) and,
// per job, creates a shader module from the job's WGSL source and a
// real render pipeline from it — the same calls the renderer makes,
// just on this thread instead of the frame thread. `poll()` on the
// main thread only harvests the outcomes; it never waits.

/// Minimal blocking executor for wgpu's adapter/device futures:
/// polls the future on this thread, parking on a condvar until its
/// waker fires. std-only (no executor dependency); used only on the
/// shader worker thread, never on the frame thread.
fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    use std::task::{Context, Poll, Wake};
    struct Signal(Arc<(Mutex<bool>, Condvar)>);
    impl Wake for Signal {
        fn wake(self: Arc<Self>) {
            let (lock, cvar) = &*self.0;
            *lock.lock().unwrap() = true;
            cvar.notify_one();
        }
    }
    let signal = Arc::new((Mutex::new(false), Condvar::new()));
    let waker = std::task::Waker::from(Arc::new(Signal(Arc::clone(&signal))));
    let mut cx = Context::from_waker(&waker);
    let mut fut = Box::pin(fut);
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(out) => return out,
            Poll::Pending => {
                let (lock, cvar) = &*signal;
                let mut notified = lock.lock().unwrap();
                while !*notified {
                    notified = cvar.wait(notified).unwrap();
                }
                *notified = false;
            }
        }
    }
}

/// Bring up a headless wgpu device on the calling (worker) thread:
/// any backend the machine offers, preferring a low-power adapter
/// and accepting a software (fallback) adapter — the VM's lavapipe
/// Vulkan driver qualifies. Fails honestly when no adapter or no
/// device exists, so jobs fail with a real message instead of
/// pretending to compile.
fn bring_up_headless_device() -> Result<wgpu::Device, String> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower,
        force_fallback_adapter: true,
        compatible_surface: None,
        ..Default::default()
    }))
    .map_err(|e| format!("no wgpu adapter available: {e:?}"))?;
    let (device, _queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
        .map_err(|e| format!("no wgpu device available: {e:?}"))?;
    Ok(device)
}

/// Compile one job for real on `device`: create a shader module from
/// the WGSL source, then a real render pipeline from it (vertex entry
/// `vs_main`, fragment entry `fs_main`, one `Bgra8UnormSrgb` target).
/// Validation errors are captured in an error scope — a bad WGSL
/// module or a pipeline the backend refuses becomes `Failed` with
/// wgpu's own message. The returned pipeline is dropped: the worker
/// proves the compile, the renderer owns the pipeline it draws with.
fn compile_with_wgpu(device: &wgpu::Device, request: &CompileRequest) -> CompileOutcome {
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(&request.name),
        source: wgpu::ShaderSource::Wgsl(std::borrow::Cow::Borrowed(&request.source)),
    });
    let _pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(&request.name),
        layout: None,
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::Bgra8UnormSrgb,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        multiview_mask: None,
        cache: None,
    });
    match block_on(scope.pop()) {
        Some(error) => CompileOutcome::Failed(format!(
            "wgpu compile of '{}' failed: {error}",
            request.name
        )),
        None => CompileOutcome::Ready,
    }
}

/// The worker thread's main loop: record its thread id, bring up the
/// headless device once, then compile requests as they arrive and
/// post each outcome. When the compiler is dropped the sender goes
/// away, `recv` fails, and the thread exits on its own.
fn shader_worker_main(
    rx: mpsc::Receiver<CompileRequest>,
    outcomes: Arc<Mutex<HashMap<u32, CompileOutcome>>>,
    thread_id: Arc<Mutex<Option<std::thread::ThreadId>>>,
) {
    *thread_id.lock().unwrap() = Some(std::thread::current().id());
    let device = bring_up_headless_device();
    while let Ok(request) = rx.recv() {
        let outcome = match &device {
            Ok(device) => compile_with_wgpu(device, &request),
            Err(message) => CompileOutcome::Failed(format!(
                "no wgpu device for background compile: {message}"
            )),
        };
        outcomes.lock().unwrap().insert(request.id, outcome);
    }
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    fn visible_page(id: u32, mip: u32, coverage: f32) -> TexturePage {
        let mut p = TexturePage::new(id, mip);
        p.visible = true;
        p.screen_coverage = coverage;
        p
    }

    #[test]
    fn page_priority_orders_visible_pages_first() {
        // Visible + big + fine mip beats visible + small + coarse;
        // invisible always scores 0, however big it was.
        let big_fine = visible_page(1, 0, 0.9);
        let small_coarse = visible_page(2, 3, 0.1);
        let mut invisible = visible_page(3, 0, 1.0);
        invisible.visible = false;
        assert!(page_priority(&big_fine) > page_priority(&small_coarse));
        assert_eq!(page_priority(&invisible), 0.0);
        assert!(page_priority(&big_fine) > 0.0);
        // Same coverage: finer mip wins.
        let mip0 = visible_page(4, 0, 0.5);
        let mip1 = visible_page(5, 1, 0.5);
        assert!(page_priority(&mip0) > page_priority(&mip1));
        // Full load order: visible first (by priority), then the
        // invisible page last; resident pages excluded entirely.
        // (The three probe pages use ids 10-12 so they cannot
        // collide with the texture's own ids 0-3.)
        let mut tex = VirtualTexture::new("t", 128, &[4]);
        let mut big_fine = visible_page(10, 0, 0.9);
        big_fine.residency = Residency::Evicted;
        let mut small_coarse = visible_page(11, 3, 0.1);
        small_coarse.residency = Residency::Evicted;
        let mut invisible = visible_page(12, 0, 1.0);
        invisible.visible = false;
        tex.pages[0] = big_fine;
        tex.pages[1] = small_coarse;
        tex.pages[2] = invisible;
        tex.pages[3].residency = Residency::Resident;
        tex.pages[3].visible = true;
        tex.pages[3].screen_coverage = 1.0;
        let order = tex.prioritized_load_order();
        assert_eq!(order[0], 10, "biggest visible page first");
        assert_eq!(order[1], 11);
        assert_eq!(order[order.len() - 1], 12, "invisible page last");
        assert!(!order.contains(&3), "resident page needs no load");
    }

    #[test]
    fn eviction_order_drops_least_useful_resident_first() {
        let mut tex = VirtualTexture::new("t", 128, &[3]);
        for p in tex.pages.iter_mut() {
            p.residency = Residency::Resident;
            p.visible = true;
            p.screen_coverage = 0.5;
        }
        tex.pages[0].screen_coverage = 0.01; // barely visible
        tex.pages[0].last_used_frame = 10;
        tex.pages[1].screen_coverage = 0.9; // hero page
        tex.pages[1].last_used_frame = 100;
        tex.pages[2].screen_coverage = 0.01;
        tex.pages[2].last_used_frame = 5; // stale AND barely visible
        let order = tex.eviction_order();
        assert_eq!(order[0], 2, "stale low-coverage page evicted first");
        assert_eq!(order[order.len() - 1], 1, "hero page evicted last");
    }

    #[test]
    fn budget_enforcement_defers_work() {
        // Fake loader: every load succeeds instantly, each page
        // costs 4 units; budget 10 units/frame -> 2 pages/frame.
        let mut tex = VirtualTexture::new("terrain", 128, &[6]);
        for p in tex.pages.iter_mut() {
            p.visible = true;
            p.screen_coverage = 0.5;
        }
        let mut sched = StreamingScheduler::new();
        sched.request_texture(&tex);
        assert_eq!(sched.queued_count(), 6);

        let mut loaded: Vec<u32> = Vec::new();
        let mut frame1 = sched
            .run_frame(10, &mut |id| {
                loaded.push(id);
                true
            })
            .unwrap();
        frame1.sort_unstable();
        assert_eq!(frame1.len(), 2, "budget 10 fits 2 x cost-4 pages");
        assert_eq!(sched.last_frame_spent, 8);
        assert_eq!(sched.last_frame_deferred, 4, "rest deferred to next frame");

        let frame2 = sched.run_frame(10, &mut |_| true).unwrap();
        assert_eq!(frame2.len(), 2);
        let frame3 = sched.run_frame(10, &mut |_| true).unwrap();
        assert_eq!(frame3.len(), 2);
        assert_eq!(sched.queued_count(), 0, "all 6 pages loaded in 3 frames");
        assert_eq!(loaded.len(), 2);

        // A page that does not fit in the remaining budget is
        // NOT skipped ahead of: the front page blocks the frame.
        let mut s2 = StreamingScheduler::new();
        s2.request(1, 9).unwrap();
        s2.request(2, 2).unwrap();
        let done = s2.run_frame(10, &mut |_| true).unwrap();
        assert_eq!(done, vec![1], "cheap page behind an expensive one waits");
        assert_eq!(s2.queued_count(), 1);
        let done = s2.run_frame(10, &mut |_| true).unwrap();
        assert_eq!(done, vec![2]);
    }

    #[test]
    fn shared_scheduler_keeps_texture_identity_for_duplicate_local_page_ids() {
        let a = VirtualTexture::new("albedo", 128, &[1]);
        let b = VirtualTexture::new("normal", 128, &[1]);
        let mut scheduler = StreamingScheduler::new();
        scheduler.request_texture(&a);
        scheduler.request_texture(&b);

        assert_eq!(scheduler.queued_count(), 2);
        assert_eq!(
            scheduler.queued_requests(),
            vec![
                LoadRequest {
                    texture_id: Some("albedo".into()),
                    page_id: 0,
                    cost: 4,
                },
                LoadRequest {
                    texture_id: Some("normal".into()),
                    page_id: 0,
                    cost: 4,
                },
            ]
        );
        assert_eq!(
            scheduler.run_frame(8, &mut |_| true),
            Err(StreamingError::TextureIdentityRequired)
        );
        assert_eq!(
            scheduler.queued_count(),
            2,
            "failed legacy call must not drain"
        );

        let mut loaded = Vec::new();
        let completed = scheduler
            .run_frame_with_request(8, &mut |request| {
                loaded.push((request.texture_id.clone(), request.page_id));
                true
            })
            .unwrap();
        assert_eq!(
            loaded,
            vec![(Some("albedo".into()), 0), (Some("normal".into()), 0)]
        );
        assert_eq!(completed.len(), 2);
        assert_eq!(scheduler.queued_count(), 0);
    }

    #[test]
    fn request_texture_refreshes_priority_cost_and_residency() {
        let mut texture = VirtualTexture::new("terrain", 128, &[4]);
        for (page, coverage) in texture.pages.iter_mut().zip([0.9, 0.6, 0.3, 0.1]) {
            page.visible = true;
            page.screen_coverage = coverage;
        }
        let mut scheduler = StreamingScheduler::new();
        scheduler.request_texture(&texture);
        assert_eq!(scheduler.queued_ids(), vec![0, 1, 2, 3]);

        // The renderer updates coverage and residency every frame. A
        // page that became resident must leave the queue, while the
        // remaining pages must follow their new priorities and costs.
        texture.pages[0].residency = Residency::Resident;
        texture.pages[1].screen_coverage = 0.2;
        texture.pages[2].screen_coverage = 0.9;
        texture.pages[3].screen_coverage = 0.5;
        texture.pages[2].load_cost = 2;
        scheduler.request_texture(&texture);

        assert_eq!(
            scheduler.queued_requests(),
            vec![
                LoadRequest {
                    texture_id: Some("terrain".into()),
                    page_id: 2,
                    cost: 2,
                },
                LoadRequest {
                    texture_id: Some("terrain".into()),
                    page_id: 3,
                    cost: 4,
                },
                LoadRequest {
                    texture_id: Some("terrain".into()),
                    page_id: 1,
                    cost: 4,
                },
            ]
        );

        let refreshed = scheduler.queued_requests();
        scheduler.request_texture(&texture);
        assert_eq!(
            scheduler.queued_requests(),
            refreshed,
            "refresh is idempotent"
        );
    }

    #[test]
    fn loader_panic_restores_request_for_a_later_frame() {
        let mut scheduler = StreamingScheduler::new();
        scheduler.request(7, 2).unwrap();
        let request = LoadRequest {
            texture_id: None,
            page_id: 7,
            cost: 2,
        };

        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ =
                scheduler.run_frame_with_request(2, &mut |_| panic!("simulated loader failure"));
        }));
        assert!(panic.is_err());
        assert_eq!(scheduler.queued_requests(), vec![request.clone()]);
        assert_eq!(scheduler.last_frame_spent, 2);
        assert_eq!(scheduler.last_frame_completed, 0);
        assert_eq!(scheduler.last_frame_deferred, 1);

        let completed = scheduler.run_frame_with_request(2, &mut |_| true).unwrap();
        assert_eq!(completed, vec![request]);
        assert_eq!(scheduler.queued_count(), 0);
    }

    #[test]
    fn max_budget_does_not_overflow_on_next_request() {
        let mut sched = StreamingScheduler::new();
        sched.request(1, u32::MAX).unwrap();
        sched.request(2, 1).unwrap();
        let mut loaded = Vec::new();

        let done = sched
            .run_frame(u32::MAX, &mut |id| {
                loaded.push(id);
                true
            })
            .unwrap();

        assert_eq!(done, vec![1]);
        assert_eq!(loaded, vec![1]);
        assert_eq!(sched.last_frame_spent, u32::MAX);
        assert_eq!(sched.queued_count(), 1);
        assert_eq!(sched.queued_ids(), vec![2]);
    }

    #[test]
    fn budget_rejects_zero_and_duplicate_requests() {
        let mut s = StreamingScheduler::new();
        assert_eq!(
            s.run_frame(0, &mut |_| true),
            Err(StreamingError::BadBudget(0))
        );
        s.request(5, 2).unwrap();
        assert_eq!(s.request(5, 2), Err(StreamingError::AlreadyQueued(5)));
        // An incomplete load still spends budget and stays queued for
        // one retry on the next frame, not repeated attempts this frame.
        let mut attempts = 0;
        let done = s
            .run_frame(10, &mut |_| {
                attempts += 1;
                false
            })
            .unwrap();
        assert!(done.is_empty());
        assert_eq!(attempts, 1);
        assert_eq!(s.queued_count(), 1);
        let done = s.run_frame(10, &mut |_| true).unwrap();
        assert_eq!(done, vec![5]);
        assert_eq!(s.queued_count(), 0);
    }

    #[test]
    fn budget_units_for_converts_duration() {
        assert_eq!(
            StreamingScheduler::budget_units_for(Duration::from_millis(2), 5),
            10
        );
        assert_eq!(
            StreamingScheduler::budget_units_for(Duration::from_millis(0), 5),
            1,
            "never a zero budget"
        );
    }

    #[test]
    fn calibrator_measures_real_loader_throughput() {
        let mut cal = BudgetCalibrator::new();
        assert_eq!(cal.samples(), 0);
        assert_eq!(cal.units_per_ms(), 0.0, "nothing measured yet");
        assert_eq!(
            cal.budget_units_for(Duration::from_millis(2)),
            1,
            "cold calibrator still yields a minimal budget"
        );
        // Fake-but-timed loader: 2 ms of real sleep per page of cost
        // 4 — the throughput is measured from wall time, not assumed.
        // Expected ~2 units/ms; the band is wide because sleep
        // overshoot varies with machine load.
        for _ in 0..10 {
            cal.measure(4, || std::thread::sleep(Duration::from_millis(2)));
        }
        assert_eq!(cal.samples(), 10);
        let rate = cal.units_per_ms();
        assert!(
            rate > 0.1 && rate < 10.0,
            "measured rate {rate} units/ms (expected ~2)"
        );
        // A longer frame buys proportionally more budget.
        assert!(
            cal.budget_units_for(Duration::from_millis(10))
                > cal.budget_units_for(Duration::from_millis(2))
        );
        // A faster loader measures faster: the same work with no
        // sleep at all must report a much higher throughput — the
        // measurement tracks reality instead of returning a constant.
        let mut fast = BudgetCalibrator::new();
        for _ in 0..10 {
            fast.measure(4, || {});
        }
        assert!(
            fast.units_per_ms() > rate * 10.0,
            "fast {} vs slow {rate}",
            fast.units_per_ms()
        );
    }

    #[test]
    fn run_frame_measured_calibrates_the_next_frame_budget() {
        let mut sched = StreamingScheduler::new();
        for i in 0..4 {
            sched.request(i, 4).unwrap();
        }
        let mut cal = BudgetCalibrator::new();
        let done = sched
            .run_frame_measured(16, &mut |_| {
                std::thread::sleep(Duration::from_millis(2));
                true
            }, &mut cal)
            .unwrap();
        assert_eq!(done.len(), 4, "all four pages load in the frame");
        assert_eq!(cal.samples(), 4, "every real load was timed");
        assert!(cal.units_per_ms() > 0.0);
        assert!(cal.budget_units_for(Duration::from_millis(2)) >= 1);
    }

    #[test]
    fn shader_jobs_complete_without_blocking_the_frame() {
        let mut compiler = ShaderCompiler::new(2);
        compiler
            .queue(1, "pbr_lit", "shaders/pbr.wgsl", 2, false)
            .unwrap();
        compiler
            .queue(2, "sky", "shaders/sky.wgsl", 1, false)
            .unwrap();
        // Before any poll: both Queued, both draw the placeholder.
        assert_eq!(compiler.state(1), Some(ShaderState::Queued));
        assert!(matches!(compiler.shader(1), ShaderRef::Placeholder(_)));
        assert!(matches!(compiler.shader(2), ShaderRef::Placeholder(_)));
        // The ready check is a poll, not a block: it returns
        // immediately even while compiles are in flight. (No worker
        // is running here, so this is the scripted path: no thread,
        // lock, join or sleep on the frame side.)
        let start = std::time::Instant::now();
        for _ in 0..1000 {
            let _ = compiler.shader(1);
        }
        assert!(
            start.elapsed() < Duration::from_millis(100),
            "1000 ready-checks must be instant, not a wait"
        );
        // Poll 1: both start compiling; the 1-step job resolves.
        compiler.poll();
        assert_eq!(compiler.state(2), Some(ShaderState::Ready));
        assert_eq!(compiler.state(1), Some(ShaderState::Compiling));
        assert!(matches!(
            compiler.shader(2),
            ShaderRef::Ready { job_id: 2, .. }
        ));
        assert!(matches!(compiler.shader(1), ShaderRef::Placeholder(_)));
        // Poll 2: the 2-step job resolves. Nothing ever waited.
        compiler.poll();
        assert_eq!(compiler.state(1), Some(ShaderState::Ready));
        assert!(matches!(
            compiler.shader(1),
            ShaderRef::Ready { job_id: 1, .. }
        ));
        assert_eq!(compiler.counts(), (0, 0, 2, 0));
    }

    #[test]
    fn shader_slots_limit_concurrency() {
        let mut compiler = ShaderCompiler::new(1);
        compiler.queue(1, "a", "a.wgsl", 1, false).unwrap();
        compiler.queue(2, "b", "b.wgsl", 1, false).unwrap();
        compiler.queue(3, "c", "c.wgsl", 1, false).unwrap();
        compiler.poll();
        assert_eq!(compiler.state(1), Some(ShaderState::Ready));
        assert_eq!(compiler.state(2), Some(ShaderState::Queued));
        compiler.poll();
        assert_eq!(compiler.state(2), Some(ShaderState::Ready));
        assert_eq!(compiler.state(3), Some(ShaderState::Queued));
        compiler.poll();
        assert_eq!(compiler.state(3), Some(ShaderState::Ready));
    }

    #[test]
    fn failed_compile_falls_back_to_placeholder() {
        let mut compiler = ShaderCompiler::new(2);
        compiler
            .queue(7, "broken", "shaders/broken.wgsl", 1, true)
            .unwrap();
        assert!(matches!(compiler.shader(7), ShaderRef::Placeholder(_)));
        compiler.poll();
        assert_eq!(compiler.state(7), Some(ShaderState::Failed));
        // Failed stays failed across further polls — no retry storm.
        compiler.poll();
        compiler.poll();
        assert_eq!(compiler.state(7), Some(ShaderState::Failed));
        // ...and the frame keeps drawing the placeholder.
        match compiler.shader(7) {
            ShaderRef::Placeholder(p) => {
                assert_eq!(p.id, "placeholder_unlit_magenta");
            }
            ShaderRef::Ready { .. } => panic!("failed shader must never report Ready"),
        }
        assert!(compiler.job(7).unwrap().error.is_some());
        // Unknown ids also get the placeholder, never a panic.
        assert!(matches!(compiler.shader(999), ShaderRef::Placeholder(_)));
        assert_eq!(compiler.state(999), None);
        // Duplicate ids are refused.
        assert_eq!(
            compiler.queue(7, "again", "x.wgsl", 1, false),
            Err(StreamingError::DuplicateShader(7))
        );
    }

    /// Minimal valid WGSL for the worker: the entry points the
    /// worker builds a pipeline from (`vs_main` / `fs_main`).
    const MINIMAL_WGSL: &str = r#"
        @vertex fn vs_main() -> @builtin(position) vec4<f32> {
            return vec4<f32>(0.0, 0.0, 0.0, 1.0);
        }
        @fragment fn fs_main() -> @location(0) vec4<f32> {
            return vec4<f32>(1.0, 0.0, 1.0, 1.0);
        }
    "#;

    /// Poll until `job_id` leaves Compiling, or the deadline passes.
    fn wait_for_resolution(compiler: &mut ShaderCompiler, job_id: u32, secs: u64) {
        let start = Instant::now();
        while compiler.state(job_id) == Some(ShaderState::Compiling)
            && start.elapsed() < Duration::from_secs(secs)
        {
            std::thread::sleep(Duration::from_millis(50));
            compiler.poll();
        }
    }

    #[test]
    fn background_worker_compiles_a_real_shader_on_a_real_thread() {
        let mut compiler = ShaderCompiler::new(2);
        assert!(compiler.start_background_worker());
        assert!(compiler.worker_running());
        assert!(
            !compiler.start_background_worker(),
            "a second worker is a no-op"
        );
        compiler
            .queue_with_source(1, "test_shader", "shaders/test.wgsl", MINIMAL_WGSL, 1, false)
            .unwrap();
        // poll() hands the job to the worker; the frame never waits.
        compiler.poll();
        assert_eq!(compiler.state(1), Some(ShaderState::Compiling));
        assert!(matches!(compiler.shader(1), ShaderRef::Placeholder(_)));
        // A real compile on a software adapter can take seconds on
        // first use (driver + pipeline compile); 30 s is the bound.
        wait_for_resolution(&mut compiler, 1, 30);
        assert_eq!(
            compiler.state(1),
            Some(ShaderState::Ready),
            "worker compile failed: {:?}",
            compiler.job(1).unwrap().error
        );
        assert!(
            compiler.job(1).unwrap().compiled_by_worker,
            "the job must be marked as worker-compiled"
        );
        // The compile really ran on the worker thread, not this one.
        let worker_thread = compiler.worker_thread_id().expect("worker thread id");
        assert_ne!(
            worker_thread,
            std::thread::current().id(),
            "compile ran on the test thread, not the worker"
        );
        assert!(matches!(
            compiler.shader(1),
            ShaderRef::Ready { job_id: 1, .. }
        ));
    }

    #[test]
    fn background_worker_reports_invalid_wgsl_as_failed() {
        let mut compiler = ShaderCompiler::new(2);
        compiler.start_background_worker();
        compiler
            .queue_with_source(
                1,
                "broken",
                "shaders/broken.wgsl",
                "this is not valid wgsl @@@",
                1,
                false,
            )
            .unwrap();
        compiler.poll();
        wait_for_resolution(&mut compiler, 1, 30);
        assert_eq!(compiler.state(1), Some(ShaderState::Failed));
        let error = compiler.job(1).unwrap().error.clone().unwrap();
        assert!(!error.is_empty(), "a failed compile must record why");
        assert!(
            compiler.job(1).unwrap().compiled_by_worker,
            "even a failed job went through the real worker"
        );
        // ...and the frame keeps drawing the placeholder.
        assert!(matches!(compiler.shader(1), ShaderRef::Placeholder(_)));
    }

    #[test]
    fn source_job_without_a_worker_follows_the_scripted_path() {
        // No worker started: a source-carrying job still resolves,
        // via steps, and is NOT marked worker-compiled.
        let mut compiler = ShaderCompiler::new(2);
        assert!(!compiler.worker_running());
        compiler
            .queue_with_source(1, "test_shader", "shaders/test.wgsl", MINIMAL_WGSL, 1, false)
            .unwrap();
        compiler.poll();
        assert_eq!(compiler.state(1), Some(ShaderState::Ready));
        assert!(!compiler.job(1).unwrap().compiled_by_worker);
    }

    #[test]
    fn serde_round_trips() {
        let mut tex = VirtualTexture::new("t", 128, &[2, 1]);
        tex.pages[0].residency = Residency::Resident;
        tex.pages[0].visible = true;
        tex.pages[0].screen_coverage = 0.75;
        let json = serde_json::to_string(&tex).unwrap();
        let back: VirtualTexture = serde_json::from_str(&json).unwrap();
        assert_eq!(tex, back);
        let mut c = ShaderCompiler::new(1);
        c.queue(1, "pbr", "p.wgsl", 3, false).unwrap();
        // ShaderJob itself is the serializable half.
        let job = c.job(1).unwrap().clone();
        let json = serde_json::to_string(&job).unwrap();
        let back: ShaderJob = serde_json::from_str(&json).unwrap();
        assert_eq!(job, back);
        let req = LoadRequest {
            texture_id: None,
            page_id: 3,
            cost: 4,
        };
        let json = serde_json::to_string(&req).unwrap();
        let back: LoadRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(req, back);
    }

    #[test]
    fn virtual_texture_construction_counts_pages() {
        let tex = VirtualTexture::new("albedo", 128, &[4, 2, 1]);
        assert_eq!(tex.pages.len(), 7);
        assert_eq!(tex.mip_levels, 3);
        assert_eq!(tex.pages[0].mip_level, 0);
        assert_eq!(tex.pages[4].mip_level, 1);
        assert_eq!(tex.pages[6].mip_level, 2);
        assert_eq!(tex.resident_count(), 0);
        // Coarser mips cost less to load.
        assert!(tex.pages[0].load_cost >= tex.pages[6].load_cost);
    }
}
