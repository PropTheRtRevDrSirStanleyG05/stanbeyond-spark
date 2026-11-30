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
//!   the placeholder and stays failed (no retry storm).
//!
//! No GPU work here: the renderer owns the real texture upload
//! and the real shader compile; this crate owns the decisions
//! (what to load next, what to draw meanwhile). See `README.md`
//! for the seam.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::time::Duration;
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
    /// what tests enforce.
    pub fn budget_units_for(duration: Duration, units_per_ms: u32) -> u32 {
        let ms = duration.as_secs_f64() * 1000.0;
        (ms * units_per_ms as f64).max(1.0) as u32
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
    /// real waiting.
    pub steps_remaining: u32,
    /// Whether this job's compile is scripted to fail (test /
    /// fault-injection hook; the real renderer sets this from
    /// the actual compile result instead).
    #[serde(default)]
    pub will_fail: bool,
    /// Error message recorded on failure, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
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

/// Async shader compilation: jobs queue in the background and
/// resolve over successive [`ShaderCompiler::poll`] calls. The
/// main thread NEVER waits: [`ShaderCompiler::shader`] is a
/// plain poll (no lock, no join, no sleep) that returns the
/// ready shader or the placeholder immediately. The real
/// renderer drives the same state machine from a background
/// thread; this model is the headless, deterministic half.
#[derive(Debug)]
pub struct ShaderCompiler {
    jobs: Vec<ShaderJob>,
    placeholder: PlaceholderShader,
    /// How many jobs may be Compiling at once (compile slots).
    pub max_concurrent: usize,
}

impl ShaderCompiler {
    pub fn new(max_concurrent: usize) -> Self {
        Self {
            jobs: Vec::new(),
            placeholder: PlaceholderShader::default(),
            max_concurrent: max_concurrent.max(1),
        }
    }

    pub fn placeholder(&self) -> &PlaceholderShader {
        &self.placeholder
    }

    /// Queue a new compile job. `steps` is how many polls the
    /// compile takes (1 = fast shader, more = slow one).
    /// `will_fail` scripts a failure (fault injection / tests).
    pub fn queue(
        &mut self,
        id: u32,
        name: impl Into<String>,
        source_ref: impl Into<String>,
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
    /// it starts queued jobs up to the slot limit and ticks
    /// each compiling job by one step, resolving the ones
    /// that hit zero. Call once per frame from the main
    /// thread; the real compile happens elsewhere.
    pub fn poll(&mut self) {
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
                job.state = ShaderState::Compiling;
                free -= 1;
            }
        }
        // Tick compiling jobs.
        for job in self.jobs.iter_mut() {
            if job.state == ShaderState::Compiling {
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
        // immediately even while compiles are in flight. (There
        // is no thread, lock, join or sleep anywhere in this
        // crate — `shader()` is a plain state read.)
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
