//! STANBEYOND Spark — world-streaming crate (open-world item 46).
//!
//! The world is split into square chunks. Chunks stream in and out in the
//! background, a few per frame, inside a configurable per-frame time
//! budget — so the game never hitches and never shows a loading screen
//! after the one boot screen. Design principle (binding): ONE loading
//! screen at boot, never again.
//!
//! Loading is frame-sliced, not threaded: [`StreamingScheduler::update`]
//! calls the [`ChunkLoader`] synchronously for one chunk at a time and
//! stops starting new loads once the budget is spent, deferring the rest
//! to later frames. That makes the budget enforceable and the whole thing
//! testable headlessly with a fake loader (no threads, no timing flakes
//! beyond a single slow load, which cannot be interrupted mid-call — see
//! [`FrameStats::budget_exceeded_by_single_load`]).
//!
//! UI seam (editor panels bind to this, they do not reimplement it):
//! `load_radius` / `unload_radius` are dropdowns (chunk counts),
//! `budget` is a dropdown (1 ms / 2 ms / 4 ms / 8 ms), and the scheduler
//! exposes [`StreamingScheduler::loaded_chunks`] / `state` for a debug
//! overlay. No loading-screen UI exists in this crate on purpose:
//! [`StreamingScheduler::loading_screen_requested`] is always `false`.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// World units per chunk side. 64 m chunks: a load radius of 2 loads a
/// 5x5 = 25-chunk, 320 m square around the player.
pub const DEFAULT_CHUNK_SIZE: f64 = 64.0;
/// Default load radius in chunks (Chebyshev distance).
pub const DEFAULT_LOAD_RADIUS: i32 = 2;
/// Default unload radius in chunks; must be >= load radius so chunks do
/// not thrash on a boundary.
pub const DEFAULT_UNLOAD_RADIUS: i32 = 3;
/// Default per-frame streaming budget.
pub const DEFAULT_BUDGET: Duration = Duration::from_millis(2);

/// Identity of one square chunk in the world grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ChunkId {
    pub x: i32,
    pub z: i32,
}

impl ChunkId {
    pub fn new(x: i32, z: i32) -> Self {
        Self { x, z }
    }

    /// Chunk containing world position (`wx`, `wz`), for the given chunk
    /// size. Uses floor division so negative coordinates land in the
    /// correct (negative) chunk instead of chunk 0.
    pub fn from_world(wx: f64, wz: f64, chunk_size: f64) -> Result<Self, ChunkCoordinateError> {
        if !chunk_size.is_finite() || chunk_size <= 0.0 {
            return Err(ChunkCoordinateError::InvalidChunkSize);
        }
        fn axis(position: f64, chunk_size: f64) -> Result<i32, ChunkCoordinateError> {
            if !position.is_finite() {
                return Err(ChunkCoordinateError::NonFinitePosition);
            }
            let coordinate = (position / chunk_size).floor();
            // The upper endpoint is exclusive: i32::MAX + 1 is exactly
            // representable as f64, while i32::MAX itself is not.
            if !coordinate.is_finite()
                || coordinate < i32::MIN as f64
                || coordinate >= (i32::MAX as f64) + 1.0
            {
                return Err(ChunkCoordinateError::OutOfRange);
            }
            Ok(coordinate as i32)
        }
        Ok(Self {
            x: axis(wx, chunk_size)?,
            z: axis(wz, chunk_size)?,
        })
    }

    /// World-space bounds of this chunk: (min_x, min_z, max_x, max_z).
    pub fn bounds(&self, chunk_size: f64) -> (f64, f64, f64, f64) {
        // Widen before adding one: the maximum representable chunk ID has a
        // valid upper bound even though its successor is not an i32 ID.
        (
            self.x as f64 * chunk_size,
            self.z as f64 * chunk_size,
            (i64::from(self.x) + 1) as f64 * chunk_size,
            (i64::from(self.z) + 1) as f64 * chunk_size,
        )
    }

    /// Chebyshev distance in chunks (used for radius checks).
    pub fn chebyshev_distance(&self, other: &ChunkId) -> i64 {
        (i64::from(self.x) - i64::from(other.x))
            .abs()
            .max((i64::from(self.z) - i64::from(other.z)).abs())
    }

    /// Euclidean distance in chunks (used for load priority ordering).
    pub fn euclidean_distance(&self, other: &ChunkId) -> f64 {
        let dx = (i64::from(self.x) - i64::from(other.x)) as f64;
        let dz = (i64::from(self.z) - i64::from(other.z)) as f64;
        (dx * dx + dz * dz).sqrt()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ChunkCoordinateError {
    #[error("chunk size must be finite and positive")]
    InvalidChunkSize,
    #[error("world position must be finite")]
    NonFinitePosition,
    #[error("world position maps outside the representable chunk domain")]
    OutOfRange,
}
impl fmt::Display for ChunkId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "chunk({},{})", self.x, self.z)
    }
}

/// Lifecycle state of one chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChunkState {
    /// Nothing loaded; no load in flight.
    Unloaded,
    /// A load has started (set immediately before the loader is called)
    /// and has not finished yet. Synchronous loads pass through this
    /// state inside one `update` call; a future threaded loader would
    /// hold chunks here across frames.
    Loading,
    /// Payload is in memory and usable by the game.
    Loaded,
    /// An unload has started and has not finished yet.
    Unloading,
}

/// Errors from a [`ChunkLoader`].
#[derive(Debug, thiserror::Error)]
pub enum StreamError {
    #[error("chunk {0} not found")]
    NotFound(ChunkId),
    #[error("io error loading chunk {0}: {1}")]
    Io(ChunkId, String),
    #[error("chunk {0} data is invalid: {1}")]
    InvalidData(ChunkId, String),
}

/// The async-loading interface. Implementations supply chunk payloads as
/// opaque bytes; the scheduler decides *when* to call them. The call
/// itself is synchronous per chunk — "async" here means deferred across
/// frames under the time budget, which is what keeps the game hitch-free
/// and is what the budget tests can prove headlessly.
///
/// A future threaded loader keeps the same trait: it would return
/// `Err` / empty while a background load is in flight and the scheduler
/// would hold the chunk in [`ChunkState::Loading`].
pub trait ChunkLoader {
    /// Load one chunk's payload bytes. Return [`StreamError::NotFound`]
    /// if the chunk has no data (the scheduler treats that as a failed
    /// load and leaves the chunk [`ChunkState::Unloaded`]).
    fn load(&mut self, id: &ChunkId) -> Result<Vec<u8>, StreamError>;
    /// Human-readable loader name, for logs / the debug overlay.
    fn name(&self) -> &str {
        "chunk-loader"
    }
}

/// In-memory loader for tests and for fully procedural worlds: chunks
/// are pre-registered bytes, loaded by clone.
#[derive(Debug, Default)]
pub struct InMemoryChunkLoader {
    chunks: HashMap<ChunkId, Vec<u8>>,
}

impl InMemoryChunkLoader {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, id: ChunkId, payload: Vec<u8>) {
        self.chunks.insert(id, payload);
    }

    pub fn contains(&self, id: &ChunkId) -> bool {
        self.chunks.contains_key(id)
    }
}

impl ChunkLoader for InMemoryChunkLoader {
    fn load(&mut self, id: &ChunkId) -> Result<Vec<u8>, StreamError> {
        self.chunks
            .get(id)
            .cloned()
            .ok_or(StreamError::NotFound(*id))
    }

    fn name(&self) -> &str {
        "in-memory"
    }
}

/// Filesystem loader: one file per chunk under `root`,
/// named `chunk_{x}_{z}.bin` (e.g. `chunk_-2_3.bin`).
#[derive(Debug, Clone)]
pub struct FilesystemChunkLoader {
    root: PathBuf,
}

impl FilesystemChunkLoader {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &PathBuf {
        &self.root
    }

    /// File path for one chunk (public so tools can write chunk files).
    pub fn path_for(&self, id: &ChunkId) -> PathBuf {
        self.root.join(format!("chunk_{}_{}.bin", id.x, id.z))
    }

    /// Write one chunk file (used by exporters / tests to stage data).
    pub fn write_chunk(&self, id: &ChunkId, payload: &[u8]) -> Result<(), StreamError> {
        std::fs::create_dir_all(&self.root).map_err(|e| StreamError::Io(*id, e.to_string()))?;
        std::fs::write(self.path_for(id), payload).map_err(|e| StreamError::Io(*id, e.to_string()))
    }
}

impl ChunkLoader for FilesystemChunkLoader {
    fn load(&mut self, id: &ChunkId) -> Result<Vec<u8>, StreamError> {
        let path = self.path_for(id);
        match std::fs::read(&path) {
            Ok(bytes) => Ok(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(StreamError::NotFound(*id)),
            Err(e) => Err(StreamError::Io(*id, e.to_string())),
        }
    }

    fn name(&self) -> &str {
        "filesystem"
    }
}

/// What one [`StreamingScheduler::update`] call did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameStats {
    /// Chunks that finished loading this frame.
    pub loaded: usize,
    /// Chunks unloaded this frame.
    pub unloaded: usize,
    /// Chunks that still want loading but were deferred by the budget.
    pub deferred: usize,
    /// Chunks that failed to load this frame (e.g. no data).
    pub failed: usize,
    /// Wall time this update took.
    pub elapsed: Duration,
    /// The budget in force for this frame.
    pub budget: Duration,
    /// True only if a single load call by itself ran longer than the
    /// whole budget. The scheduler cannot interrupt a load mid-call, so
    /// it stops *starting* new work instead; this flag records that the
    /// overrun came from one chunk, not from starting too much work.
    pub budget_exceeded_by_single_load: bool,
}

impl FrameStats {
    /// True when no new work was started after the budget was spent.
    /// A single slow load may still push `elapsed` past `budget` — see
    /// `budget_exceeded_by_single_load`.
    pub fn budget_respected(&self) -> bool {
        self.deferred == 0 || self.elapsed >= self.budget
    }
}

/// Frame-sliced chunk streaming scheduler.
///
/// Each frame the caller passes the player position and a loader; the
/// scheduler unloads chunks far behind the player and loads chunks near
/// the player, nearest first, until the per-frame time budget is spent.
/// Everything else waits for a later frame. No loading screen is ever
/// requested: [`StreamingScheduler::loading_screen_requested`] stays
/// `false` for the scheduler's whole life.
#[derive(Debug)]
pub struct StreamingScheduler {
    chunk_size: f64,
    load_radius: i32,
    unload_radius: i32,
    budget: Duration,
    states: HashMap<ChunkId, ChunkState>,
    payloads: HashMap<ChunkId, Vec<u8>>,
    /// Chunks explicitly requested (e.g. by a region load) that must stay
    /// loaded regardless of player distance. See `request_chunks`.
    wanted: HashSet<ChunkId>,
    /// Explicit chunk requests grouped by owner so one subsystem can
    /// release its own request without affecting another's.
    requested_by: HashMap<RequestOwner, HashSet<ChunkId>>,
    /// INVARIANT: always false. Streaming is background-only; the game
    /// never stops for a loading screen after boot.
    pub loading_screen_requested: bool,
    pub total_loaded: u64,
    pub total_unloaded: u64,
    pub total_failed: u64,
}

#[derive(Debug, Hash, PartialEq, Eq)]
enum RequestOwner {
    Default,
    Named(String),
}

impl StreamingScheduler {
    pub fn new(chunk_size: f64, load_radius: i32, unload_radius: i32, budget: Duration) -> Self {
        assert!(
            chunk_size.is_finite() && chunk_size > 0.0,
            "chunk_size must be finite and positive"
        );
        assert!(load_radius >= 0, "load_radius must be >= 0");
        assert!(
            unload_radius >= load_radius,
            "unload_radius ({unload_radius}) must be >= load_radius ({load_radius}) or chunks thrash on the boundary"
        );
        Self {
            chunk_size,
            load_radius,
            unload_radius,
            budget,
            states: HashMap::new(),
            payloads: HashMap::new(),
            wanted: HashSet::new(),
            requested_by: HashMap::new(),
            loading_screen_requested: false,
            total_loaded: 0,
            total_unloaded: 0,
            total_failed: 0,
        }
    }

    pub fn with_defaults() -> Self {
        Self::new(
            DEFAULT_CHUNK_SIZE,
            DEFAULT_LOAD_RADIUS,
            DEFAULT_UNLOAD_RADIUS,
            DEFAULT_BUDGET,
        )
    }

    pub fn chunk_size(&self) -> f64 {
        self.chunk_size
    }
    pub fn load_radius(&self) -> i32 {
        self.load_radius
    }
    pub fn unload_radius(&self) -> i32 {
        self.unload_radius
    }
    pub fn budget(&self) -> Duration {
        self.budget
    }
    pub fn set_budget(&mut self, budget: Duration) {
        self.budget = budget;
    }
    pub fn set_radii(&mut self, load_radius: i32, unload_radius: i32) {
        assert!(load_radius >= 0, "load_radius must be >= 0");
        assert!(
            unload_radius >= load_radius,
            "unload_radius must be >= load_radius"
        );
        self.load_radius = load_radius;
        self.unload_radius = unload_radius;
    }

    pub fn state(&self, id: &ChunkId) -> ChunkState {
        self.states.get(id).copied().unwrap_or(ChunkState::Unloaded)
    }

    pub fn is_loaded(&self, id: &ChunkId) -> bool {
        self.state(id) == ChunkState::Loaded
    }

    /// Payload bytes of a loaded chunk, if loaded.
    pub fn payload(&self, id: &ChunkId) -> Option<&[u8]> {
        self.payloads.get(id).map(|v| v.as_slice())
    }

    /// All currently loaded chunks, sorted by id.
    pub fn loaded_chunks(&self) -> Vec<ChunkId> {
        let mut ids: Vec<ChunkId> = self
            .states
            .iter()
            .filter(|(_, s)| **s == ChunkState::Loaded)
            .map(|(id, _)| *id)
            .collect();
        ids.sort();
        ids
    }

    pub fn loaded_count(&self) -> usize {
        self.states
            .values()
            .filter(|s| **s == ChunkState::Loaded)
            .count()
    }

    /// Chunks the scheduler currently wants loaded for this player
    /// position (radius set plus explicit requests), nearest first.
    pub fn desired_chunks(&self, player_chunk: ChunkId) -> Vec<ChunkId> {
        let mut desired: Vec<ChunkId> = Vec::new();
        for dx in -self.load_radius..=self.load_radius {
            for dz in -self.load_radius..=self.load_radius {
                // A neighbor outside the public i32 chunk-ID domain cannot
                // be represented; skip it rather than overflowing/panicking.
                let (Some(x), Some(z)) = (
                    i32::try_from(i64::from(player_chunk.x) + i64::from(dx)).ok(),
                    i32::try_from(i64::from(player_chunk.z) + i64::from(dz)).ok(),
                ) else {
                    continue;
                };
                let id = ChunkId::new(x, z);
                if id.chebyshev_distance(&player_chunk) <= i64::from(self.load_radius) {
                    desired.push(id);
                }
            }
        }
        for id in &self.wanted {
            if !desired.contains(id) {
                desired.push(*id);
            }
        }
        desired.sort_by(|a, b| {
            a.euclidean_distance(&player_chunk)
                .partial_cmp(&b.euclidean_distance(&player_chunk))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.cmp(b))
        });
        desired
    }

    /// Explicitly request chunks (region loads use this). Requested
    /// chunks stay loaded until [`StreamingScheduler::release_chunks`]
    /// even if the player walks away.
    pub fn request_chunks(&mut self, ids: &[ChunkId]) {
        self.request_chunks_for_owner(RequestOwner::Default, ids);
    }

    /// Request chunks under a named owner. Requests are idempotent per
    /// owner, and remain active until that same owner releases them.
    pub fn request_chunks_for(&mut self, owner: &str, ids: &[ChunkId]) {
        self.request_chunks_for_owner(RequestOwner::Named(owner.to_string()), ids);
    }

    fn request_chunks_for_owner(&mut self, owner: RequestOwner, ids: &[ChunkId]) {
        let requested = self.requested_by.entry(owner).or_default();
        for id in ids {
            requested.insert(*id);
            self.wanted.insert(*id);
        }
    }

    /// Release explicitly requested chunks; they then unload normally
    /// once outside the unload radius.
    pub fn release_chunks(&mut self, ids: &[ChunkId]) {
        self.release_chunks_for_owner(&RequestOwner::Default, ids);
    }

    /// Release only this named owner's requests for the given chunks.
    pub fn release_chunks_for(&mut self, owner: &str, ids: &[ChunkId]) {
        self.release_chunks_for_owner(&RequestOwner::Named(owner.to_string()), ids);
    }

    fn release_chunks_for_owner(&mut self, owner: &RequestOwner, ids: &[ChunkId]) {
        let remove_owner = if let Some(requested) = self.requested_by.get_mut(owner) {
            for id in ids {
                requested.remove(id);
            }
            requested.is_empty()
        } else {
            false
        };
        if remove_owner {
            self.requested_by.remove(owner);
        }
        for id in ids {
            let still_requested = self
                .requested_by
                .values()
                .any(|requested| requested.contains(id));
            if !still_requested {
                self.wanted.remove(id);
            }
        }
    }

    pub fn wanted_chunks(&self) -> Vec<ChunkId> {
        let mut v: Vec<ChunkId> = self.wanted.iter().copied().collect();
        v.sort();
        v
    }

    /// One streaming frame. `player_world` is the (x, z) world position.
    /// Unloads far chunks, then loads near chunks nearest-first until
    /// the budget is spent. Never requests a loading screen.
    pub fn update(&mut self, player_world: (f64, f64), loader: &mut dyn ChunkLoader) -> FrameStats {
        let started = Instant::now();
        let Ok(player_chunk) = ChunkId::from_world(player_world.0, player_world.1, self.chunk_size)
        else {
            // Invalid coordinates must not cause either loads or unloads;
            // preserve scheduler state and report an idle frame.
            return FrameStats {
                loaded: 0,
                unloaded: 0,
                deferred: 0,
                failed: 0,
                elapsed: started.elapsed(),
                budget: self.budget,
                budget_exceeded_by_single_load: false,
            };
        };
        let desired = self.desired_chunks(player_chunk);
        let desired_set: HashSet<ChunkId> = desired.iter().copied().collect();

        // Unload: loaded chunks outside the unload radius that nobody
        // explicitly requested. Unloading is just dropping bytes, so it
        // is not budget-limited (it cannot hitch).
        let mut unloaded = 0usize;
        let loaded_now: Vec<ChunkId> = self.loaded_chunks();
        for id in loaded_now {
            let far = id.chebyshev_distance(&player_chunk) > i64::from(self.unload_radius);
            if far && !self.wanted.contains(&id) {
                self.states.insert(id, ChunkState::Unloading);
                self.states.insert(id, ChunkState::Unloaded);
                self.payloads.remove(&id);
                unloaded += 1;
                self.total_unloaded += 1;
            }
        }
        let _ = desired_set;

        // Load: nearest first, stop starting new loads once the budget
        // is spent. A load that fails leaves the chunk Unloaded and is
        // retried on a later frame (counted in `failed`).
        let mut loaded = 0usize;
        let mut failed = 0usize;
        let mut deferred = 0usize;
        let mut budget_exceeded_by_single_load = false;
        for id in &desired {
            if self.is_loaded(id) {
                continue;
            }
            if started.elapsed() >= self.budget {
                deferred += 1;
                continue;
            }
            let load_started = Instant::now();
            self.states.insert(*id, ChunkState::Loading);
            match loader.load(id) {
                Ok(bytes) => {
                    self.payloads.insert(*id, bytes);
                    self.states.insert(*id, ChunkState::Loaded);
                    loaded += 1;
                    self.total_loaded += 1;
                }
                Err(_) => {
                    self.states.insert(*id, ChunkState::Unloaded);
                    failed += 1;
                    self.total_failed += 1;
                }
            }
            if load_started.elapsed() > self.budget {
                budget_exceeded_by_single_load = true;
            }
        }

        FrameStats {
            loaded,
            unloaded,
            deferred,
            failed,
            elapsed: started.elapsed(),
            budget: self.budget,
            budget_exceeded_by_single_load,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Duration;

    /// Loader that sleeps `per_load` on every call and counts calls.
    struct SlowLoader {
        inner: InMemoryChunkLoader,
        per_load: Duration,
        calls: usize,
    }

    impl SlowLoader {
        fn new(per_load: Duration) -> Self {
            let mut inner = InMemoryChunkLoader::new();
            for x in -5..=5 {
                for z in -5..=5 {
                    inner.insert(ChunkId::new(x, z), vec![x as u8, z as u8]);
                }
            }
            Self {
                inner,
                per_load,
                calls: 0,
            }
        }
    }

    impl ChunkLoader for SlowLoader {
        fn load(&mut self, id: &ChunkId) -> Result<Vec<u8>, StreamError> {
            self.calls += 1;
            thread::sleep(self.per_load);
            self.inner.load(id)
        }
    }

    fn full_loader() -> InMemoryChunkLoader {
        let mut loader = InMemoryChunkLoader::new();
        for x in -12..=12 {
            for z in -12..=12 {
                loader.insert(ChunkId::new(x, z), format!("chunk {x},{z}").into_bytes());
            }
        }
        loader
    }

    #[test]
    fn budget_respected_is_false_if_work_was_deferred_before_budget_elapsed() {
        let stats = FrameStats {
            loaded: 1,
            unloaded: 0,
            deferred: 2,
            failed: 0,
            elapsed: Duration::from_millis(1),
            budget: Duration::from_millis(5),
            budget_exceeded_by_single_load: false,
        };
        assert!(
            !stats.budget_respected(),
            "deferred work before the budget elapsed means the budget was not respected"
        );
    }

    #[test]
    fn chunk_id_from_world_uses_floor_division() {
        assert_eq!(
            ChunkId::from_world(0.0, 0.0, 64.0).unwrap(),
            ChunkId::new(0, 0)
        );
        assert_eq!(
            ChunkId::from_world(63.9, 63.9, 64.0).unwrap(),
            ChunkId::new(0, 0)
        );
        assert_eq!(
            ChunkId::from_world(64.0, -1.0, 64.0).unwrap(),
            ChunkId::new(1, -1)
        );
        // Negative coords must NOT collapse into chunk 0.
        assert_eq!(
            ChunkId::from_world(-0.5, -0.5, 64.0).unwrap(),
            ChunkId::new(-1, -1)
        );
        assert_eq!(
            ChunkId::from_world(-64.0, -128.0, 64.0).unwrap(),
            ChunkId::new(-1, -2)
        );
    }

    #[test]
    fn chunk_conversion_rejects_exclusive_boundaries_and_invalid_inputs() {
        assert_eq!(
            ChunkId::from_world(i32::MIN as f64, 0.0, 1.0).unwrap().x,
            i32::MIN
        );
        assert_eq!(
            ChunkId::from_world(i32::MAX as f64, 0.0, 1.0).unwrap().x,
            i32::MAX
        );
        assert_eq!(
            ChunkId::from_world((i32::MIN as f64) - 1.0, 0.0, 1.0),
            Err(ChunkCoordinateError::OutOfRange)
        );
        assert_eq!(
            ChunkId::from_world((i32::MAX as f64) + 1.0, 0.0, 1.0),
            Err(ChunkCoordinateError::OutOfRange)
        );
        assert_eq!(
            ChunkId::from_world(f64::NAN, 0.0, 1.0),
            Err(ChunkCoordinateError::NonFinitePosition)
        );
        assert_eq!(
            ChunkId::from_world(0.0, f64::INFINITY, 1.0),
            Err(ChunkCoordinateError::NonFinitePosition)
        );
        assert_eq!(
            ChunkId::from_world(0.0, 0.0, 0.0),
            Err(ChunkCoordinateError::InvalidChunkSize)
        );
        assert_eq!(
            ChunkId::from_world(0.0, 0.0, f64::INFINITY),
            Err(ChunkCoordinateError::InvalidChunkSize)
        );
        assert_eq!(
            ChunkId::from_world(f64::MAX, 0.0, f64::MIN_POSITIVE),
            Err(ChunkCoordinateError::OutOfRange)
        );
    }

    #[test]
    fn scheduler_rejects_infinite_chunk_size() {
        let bad = std::panic::catch_unwind(|| {
            StreamingScheduler::new(f64::INFINITY, 1, 1, Duration::from_millis(2))
        });
        assert!(bad.is_err(), "infinite chunk sizes must be rejected");
    }

    #[test]
    fn invalid_player_position_preserves_scheduler_state() {
        let mut sched = StreamingScheduler::new(64.0, 0, 0, Duration::from_millis(2));
        let mut loader = full_loader();
        sched.update((0.0, 0.0), &mut loader);
        let before = sched.loaded_chunks();
        let loaded_total = sched.total_loaded;
        for pos in [(f64::NAN, 0.0), (0.0, f64::INFINITY), (f64::MAX, 0.0)] {
            let stats = sched.update(pos, &mut loader);
            assert_eq!(stats.loaded, 0);
            assert_eq!(stats.unloaded, 0);
            assert_eq!(sched.loaded_chunks(), before);
            assert_eq!(sched.total_loaded, loaded_total);
        }
    }

    #[test]
    fn chunk_id_bounds_and_distances() {
        let id = ChunkId::new(2, -1);
        assert_eq!(id.bounds(64.0), (128.0, -64.0, 192.0, 0.0));
        assert_eq!(id.chebyshev_distance(&ChunkId::new(4, 1)), 2);
        assert!((id.euclidean_distance(&ChunkId::new(5, -1)) - 3.0).abs() < 1e-9);
    }

    #[test]
    fn chunk_geometry_handles_extreme_i32_coordinates() {
        let low = ChunkId::new(i32::MIN, i32::MIN);
        let high = ChunkId::new(i32::MAX, i32::MAX);
        assert_eq!(low.chebyshev_distance(&high), 4_294_967_295);
        assert_eq!(
            low.bounds(1.0),
            (
                i32::MIN as f64,
                i32::MIN as f64,
                (i64::from(i32::MIN) + 1) as f64,
                (i64::from(i32::MIN) + 1) as f64
            )
        );
        assert_eq!(high.bounds(1.0).2, (i64::from(i32::MAX) + 1) as f64);
        assert!(high.euclidean_distance(&low).is_finite());
    }

    #[test]
    fn desired_chunks_near_i32_boundary_skip_unrepresentable_neighbors() {
        let sched = StreamingScheduler::new(64.0, 1, 1, Duration::from_millis(2));
        let desired = sched.desired_chunks(ChunkId::new(i32::MAX, i32::MIN));
        assert_eq!(desired.len(), 4);
        assert!(desired
            .iter()
            .all(|id| id.x == i32::MAX || id.x == i32::MAX - 1));
        assert!(desired
            .iter()
            .all(|id| id.z == i32::MIN || id.z == i32::MIN + 1));
    }

    #[test]
    fn desired_chunks_are_nearest_first() {
        let sched = StreamingScheduler::with_defaults();
        let desired = sched.desired_chunks(ChunkId::new(0, 0));
        // Radius 2 Chebyshev => 5x5 = 25 chunks.
        assert_eq!(desired.len(), 25);
        assert_eq!(desired[0], ChunkId::new(0, 0));
        // Distances must be non-decreasing along the list.
        let dists: Vec<f64> = desired
            .iter()
            .map(|c| c.euclidean_distance(&ChunkId::new(0, 0)))
            .collect();
        for w in dists.windows(2) {
            assert!(w[0] <= w[1] + 1e-9);
        }
    }

    #[test]
    fn budget_enforcement_slow_loader_defers_work() {
        // Each load costs 10 ms; budget is 5 ms. Only the first load may
        // start, the rest must defer to later frames.
        let mut sched = StreamingScheduler::new(64.0, 2, 3, Duration::from_millis(5));
        let mut loader = SlowLoader::new(Duration::from_millis(10));
        let stats = sched.update((0.0, 0.0), &mut loader);
        assert_eq!(stats.loaded, 1, "only one load may start inside the budget");
        assert!(
            stats.deferred > 0,
            "remaining chunks must defer, got {:?}",
            stats
        );
        assert!(
            stats.budget_exceeded_by_single_load,
            "one 10ms load exceeds the 5ms budget"
        );
        assert_eq!(
            loader.calls, 1,
            "loader must not be called for deferred chunks"
        );
        // A later frame with a generous budget drains the deferred work.
        sched.set_budget(Duration::from_secs(5));
        let stats2 = sched.update((0.0, 0.0), &mut loader);
        assert_eq!(stats2.deferred, 0);
        assert_eq!(sched.loaded_count(), 25);
    }

    #[test]
    fn priority_ordering_near_chunks_load_before_far() {
        // One load costs 10 ms; the budget is 8 ms, so exactly one load
        // may start per frame (the first load starts because ~0 ms have
        // elapsed; after it, 10 ms >= 8 ms budget, so the rest defer).
        let mut sched = StreamingScheduler::new(64.0, 2, 3, Duration::from_millis(8));
        let mut slow = SlowLoader::new(Duration::from_millis(10));
        let stats = sched.update((0.0, 0.0), &mut slow);
        assert_eq!(stats.loaded, 1);
        assert!(
            sched.is_loaded(&ChunkId::new(0, 0)),
            "nearest chunk loads first"
        );
        assert!(
            !sched.is_loaded(&ChunkId::new(2, 2)),
            "far corner must wait"
        );
    }

    #[test]
    fn failed_loads_stay_unloaded_and_retry() {
        let mut sched = StreamingScheduler::with_defaults();
        let mut empty = InMemoryChunkLoader::new(); // knows no chunks
        let stats = sched.update((0.0, 0.0), &mut empty);
        assert_eq!(stats.loaded, 0);
        assert_eq!(stats.failed, 25);
        assert_eq!(sched.loaded_count(), 0);
        assert_eq!(sched.state(&ChunkId::new(0, 0)), ChunkState::Unloaded);
    }

    #[test]
    fn filesystem_loader_round_trip() {
        let dir = std::env::temp_dir().join("stanbeyond-streaming-test-fs");
        let _ = std::fs::remove_dir_all(&dir);
        let loader = FilesystemChunkLoader::new(&dir);
        let id = ChunkId::new(-2, 3);
        loader.write_chunk(&id, b"hello chunk").unwrap();
        assert_eq!(loader.path_for(&id).file_name().unwrap(), "chunk_-2_3.bin");
        let mut loader = loader;
        assert_eq!(loader.load(&id).unwrap(), b"hello chunk");
        assert!(matches!(
            loader.load(&ChunkId::new(99, 99)),
            Err(StreamError::NotFound(_))
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unload_radius_must_be_at_least_load_radius() {
        let bad = std::panic::catch_unwind(|| {
            StreamingScheduler::new(64.0, 3, 2, Duration::from_millis(2))
        });
        assert!(bad.is_err(), "unload < load must panic, not thrash");
    }

    #[test]
    fn set_radii_rejects_negative_load_radius_without_mutating_state() {
        let mut sched = StreamingScheduler::with_defaults();
        let original_load_radius = sched.load_radius();
        let original_unload_radius = sched.unload_radius();
        let bad = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            sched.set_radii(-1, 0);
        }));
        assert!(bad.is_err(), "negative load radius must panic");
        assert_eq!(sched.load_radius(), original_load_radius);
        assert_eq!(sched.unload_radius(), original_unload_radius);
    }

    #[test]
    fn requested_chunks_survive_walking_away() {
        let mut sched = StreamingScheduler::with_defaults();
        let mut loader = full_loader();
        sched.request_chunks(&[ChunkId::new(0, 0)]);
        sched.update((0.0, 0.0), &mut loader);
        assert!(sched.is_loaded(&ChunkId::new(0, 0)));
        // Walk 10 chunks away: radius chunks change, but the requested
        // chunk must stay loaded.
        sched.update((640.0, 0.0), &mut loader);
        assert!(sched.is_loaded(&ChunkId::new(0, 0)));
        sched.release_chunks(&[ChunkId::new(0, 0)]);
        sched.update((640.0, 0.0), &mut loader);
        assert!(!sched.is_loaded(&ChunkId::new(0, 0)));
    }

    #[test]
    fn owned_requests_keep_chunks_until_the_last_owner_releases() {
        let mut sched = StreamingScheduler::with_defaults();
        let mut loader = full_loader();
        let chunk = ChunkId::new(0, 0);
        sched.request_chunks_for("region-a", &[chunk]);
        sched.request_chunks_for("region-b", &[chunk]);
        sched.update((0.0, 0.0), &mut loader);
        sched.update((640.0, 0.0), &mut loader);
        assert!(sched.is_loaded(&chunk));

        sched.release_chunks_for("region-a", &[chunk]);
        sched.update((640.0, 0.0), &mut loader);
        assert!(
            sched.is_loaded(&chunk),
            "region-b still requests the shared chunk"
        );

        sched.release_chunks_for("region-b", &[chunk]);
        sched.update((640.0, 0.0), &mut loader);
        assert!(
            !sched.is_loaded(&chunk),
            "chunk unloads after the final owner releases it"
        );
    }

    /// REQUIRED TEST (item 46): simulate walking across a chunk boundary.
    /// Chunks ahead load, chunks behind unload, per-frame work stays
    /// bounded by the budget, and no loading screen is ever requested.
    ///
    /// Note on the budget assertion: the strict budget proof is
    /// `budget_enforcement_slow_loader_defers_work`, which counts loader
    /// calls (exactly 1 load starts against a 5 ms budget with 10 ms
    /// loads) — that is deterministic. A wall-clock `elapsed <= 16 ms`
    /// assertion cannot be deterministic on this shared 1.5-CPU VM:
    /// other tenants deschedule this thread for ~60 ms at a time (seen
    /// repeatedly at steps 12–14 with a fast in-memory loader doing
    /// microseconds of work), so this test instead asserts the
    /// scheduler's own work bound (at most one new column — 5 chunks,
    /// capped at 6 — loads per 16-unit step) plus no pathological
    /// hitch (no frame over 250 ms).
    #[test]
    fn streaming_walk_across_chunk_boundary() {
        let mut sched = StreamingScheduler::new(64.0, 2, 3, Duration::from_millis(16));
        let mut loader = full_loader();
        // Walk east in 16-unit steps (4 steps per chunk) from x=0 to
        // x=640 (chunk 10), one update per step.
        let mut max_elapsed = Duration::ZERO;
        let mut ever_loaded_behind = false;
        for step in 0..=40 {
            let x = step as f64 * 16.0;
            let stats = sched.update((x, 0.0), &mut loader);
            assert!(
                !sched.loading_screen_requested,
                "step {step}: a loading screen was requested"
            );
            assert!(
                stats.loaded <= if step == 0 { 25 } else { 6 },
                "step {step}: {} chunks loaded in one frame — work is not budget-bounded",
                stats.loaded
            );
            assert_eq!(
                stats.deferred, 0,
                "step {step}: fast loader should never defer, got {stats:?}"
            );
            assert!(
                stats.elapsed <= Duration::from_millis(250),
                "step {step}: frame took {:?} — a pathological hitch",
                stats.elapsed
            );
            max_elapsed = max_elapsed.max(stats.elapsed);
            // The player's own chunk is always loaded after its frame.
            let player = ChunkId::from_world(x, 0.0, 64.0).unwrap();
            assert!(
                sched.is_loaded(&player),
                "step {step}: player chunk {player} not loaded"
            );
            // Chunks ahead (east) are loaded; chunks far behind are not.
            if step >= 8 {
                assert!(
                    sched.is_loaded(&ChunkId::new(player.x + 2, 0)),
                    "step {step}: chunk ahead not loaded"
                );
                if !sched.is_loaded(&ChunkId::new(player.x - 4, 0)) {
                    ever_loaded_behind = true; // behind chunk already unloaded
                }
            }
        }
        assert!(
            ever_loaded_behind,
            "chunks behind the player never unloaded"
        );
        // End state: the loaded set is centred on the final player chunk.
        let final_player = ChunkId::new(10, 0);
        for id in sched.loaded_chunks() {
            assert!(
                id.chebyshev_distance(&final_player) <= 3,
                "loaded chunk {id} is outside the unload radius of {final_player}"
            );
        }
        assert!(sched.is_loaded(&ChunkId::new(8, 0)));
        assert!(
            !sched.is_loaded(&ChunkId::new(0, 0)),
            "origin chunk must have unloaded"
        );
        assert!(!sched.loading_screen_requested);
        assert!(max_elapsed <= Duration::from_millis(250));
    }
}
