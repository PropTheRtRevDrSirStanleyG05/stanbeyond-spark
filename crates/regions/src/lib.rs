//! STANBEYOND Spark — regions crate (open-world item 51).
//!
//! World Partition-style region management plus the world-composition
//! editor view.
//!
//! A [`Region`] is a named set of chunks with a bounds rect; regions
//! are nestable (a region may list child region names, e.g. a "Town"
//! region inside a "Valley" region). The [`RegionManager`] owns the
//! region table. Loading and unloading a region goes through the
//! world-streaming scheduler through owner-scoped chunk requests and
//! `update`, so overlapping regions can release their own requests
//! without unloading chunks another region still needs.
//!
//! The game and the editor load regions through the SAME function,
//! [`load_region`] / [`unload_region`]. The editor adds only a view
//! model on top ([`EditorView`]: which regions are loaded in the
//! editor, per-region visibility/lock flags, the region list as data).
//! The editor panels bind to `EditorView` + `RegionManager`; they do
//! not reimplement loading.
//!
//! UI seam: region list rows show name / chunk count / loaded /
//! visible (checkbox) / locked (checkbox); loading a region is a
//! button that calls `load_region_in_editor`, which is the same path
//! the game uses at runtime.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;
use world_streaming::{ChunkId, ChunkLoader, StreamingScheduler};

/// Inclusive chunk-coordinate bounds rect of a region.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bounds {
    pub min_x: i32,
    pub min_z: i32,
    pub max_x: i32,
    pub max_z: i32,
}

impl Bounds {
    pub fn from_chunks(chunks: &BTreeSet<ChunkId>) -> Option<Self> {
        if chunks.is_empty() {
            return None;
        }
        let min_x = chunks.iter().map(|c| c.x).min().unwrap();
        let max_x = chunks.iter().map(|c| c.x).max().unwrap();
        let min_z = chunks.iter().map(|c| c.z).min().unwrap();
        let max_z = chunks.iter().map(|c| c.z).max().unwrap();
        Some(Self {
            min_x,
            min_z,
            max_x,
            max_z,
        })
    }

    /// All chunks inside the rect (inclusive).
    pub fn all_chunks(&self) -> BTreeSet<ChunkId> {
        let mut out = BTreeSet::new();
        for x in self.min_x..=self.max_x {
            for z in self.min_z..=self.max_z {
                out.insert(ChunkId::new(x, z));
            }
        }
        out
    }

    pub fn contains(&self, chunk: &ChunkId) -> bool {
        chunk.x >= self.min_x
            && chunk.x <= self.max_x
            && chunk.z >= self.min_z
            && chunk.z <= self.max_z
    }

    /// Number of chunks in the inclusive rect, or `None` if it cannot fit in `usize`.
    pub fn chunk_count(&self) -> Option<usize> {
        let width = i64::from(self.max_x) - i64::from(self.min_x) + 1;
        let height = i64::from(self.max_z) - i64::from(self.min_z) + 1;
        let width = usize::try_from(width).ok()?;
        let height = usize::try_from(height).ok()?;
        width.checked_mul(height)
    }
}

/// A named set of chunks. Regions nest: `children` names sub-regions
/// (which must exist in the same [`RegionManager`]); loading a region
/// loads its own chunks only — children load separately, so the editor
/// can show a parent without its children.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(from = "RegionRaw")]
pub struct Region {
    pub name: String,
    chunks: BTreeSet<ChunkId>,
    /// Bounds rect enclosing `chunks` (None for an empty region).
    bounds: Option<Bounds>,
    /// Child region names (nesting).
    pub children: Vec<String>,
    /// Parent region name, if this region is nested inside another.
    pub parent: Option<String>,
}

#[derive(Deserialize)]
struct RegionRaw {
    name: String,
    chunks: BTreeSet<ChunkId>,
    #[serde(default)]
    bounds: Option<Bounds>,
    #[serde(default)]
    children: Vec<String>,
    #[serde(default)]
    parent: Option<String>,
}

impl From<RegionRaw> for Region {
    fn from(raw: RegionRaw) -> Self {
        let _serialized_bounds = raw.bounds;
        let bounds = Bounds::from_chunks(&raw.chunks);
        Self {
            name: raw.name,
            chunks: raw.chunks,
            bounds,
            children: raw.children,
            parent: raw.parent,
        }
    }
}

impl Region {
    pub fn new(name: impl Into<String>, chunks: BTreeSet<ChunkId>) -> Self {
        let bounds = Bounds::from_chunks(&chunks);
        Self {
            name: name.into(),
            chunks,
            bounds,
            children: Vec::new(),
            parent: None,
        }
    }

    /// Region covering a whole bounds rect.
    pub fn from_bounds(name: impl Into<String>, bounds: Bounds) -> Self {
        Self::new(name, bounds.all_chunks())
    }

    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    pub fn chunks(&self) -> &BTreeSet<ChunkId> {
        &self.chunks
    }

    pub fn bounds(&self) -> Option<Bounds> {
        self.bounds
    }

    pub fn replace_chunks(&mut self, chunks: BTreeSet<ChunkId>) {
        self.bounds = Bounds::from_chunks(&chunks);
        self.chunks = chunks;
    }

    pub fn insert_chunk(&mut self, chunk: ChunkId) -> bool {
        let inserted = self.chunks.insert(chunk);
        if inserted {
            self.bounds = Bounds::from_chunks(&self.chunks);
        }
        inserted
    }

    pub fn remove_chunk(&mut self, chunk: &ChunkId) -> bool {
        let removed = self.chunks.remove(chunk);
        if removed {
            self.bounds = Bounds::from_chunks(&self.chunks);
        }
        removed
    }

    pub fn contains(&self, chunk: &ChunkId) -> bool {
        self.chunks.contains(chunk)
    }

    pub fn add_child(&mut self, child_name: impl Into<String>) {
        let child = child_name.into();
        if !self.children.contains(&child) {
            self.children.push(child);
        }
    }
}

/// Errors from region operations.
#[derive(Debug, thiserror::Error)]
pub enum RegionError {
    #[error("region \"{0}\" does not exist")]
    NotFound(String),
    #[error("region \"{0}\" already exists")]
    AlreadyExists(String),
}

/// Owns the region table for one world.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct RegionManager {
    regions: HashMap<String, Region>,
    active_requests: Mutex<HashMap<String, BTreeSet<ChunkId>>>,
}

impl RegionManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_region(&mut self, region: Region) -> Result<(), RegionError> {
        if self.regions.contains_key(&region.name) {
            return Err(RegionError::AlreadyExists(region.name));
        }
        self.regions.insert(region.name.clone(), region);
        Ok(())
    }

    pub fn get(&self, name: &str) -> Option<&Region> {
        self.regions.get(name)
    }

    pub fn get_mut(&mut self, name: &str) -> Option<&mut Region> {
        self.regions.get_mut(name)
    }

    pub fn remove(&mut self, name: &str) -> Option<Region> {
        self.regions.remove(name)
    }

    pub fn region_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.regions.keys().cloned().collect();
        names.sort();
        names
    }

    pub fn region_count(&self) -> usize {
        self.regions.len()
    }

    /// Chunks of a region, or an error if it does not exist.
    pub fn region_chunks(&self, name: &str) -> Result<Vec<ChunkId>, RegionError> {
        let region = self
            .get(name)
            .ok_or_else(|| RegionError::NotFound(name.to_string()))?;
        Ok(region.chunks.iter().copied().collect())
    }

    /// A region plus all its descendants' chunks (recursive, cycle-safe).
    pub fn region_chunks_recursive(&self, name: &str) -> Result<Vec<ChunkId>, RegionError> {
        let mut out = BTreeSet::new();
        let mut stack = vec![name.to_string()];
        let mut seen = BTreeSet::new();
        while let Some(current) = stack.pop() {
            if !seen.insert(current.clone()) {
                continue;
            }
            let region = self
                .get(&current)
                .ok_or_else(|| RegionError::NotFound(current.clone()))?;
            out.extend(region.chunks.iter().copied());
            stack.extend(region.children.iter().cloned());
        }
        Ok(out.into_iter().collect())
    }
}

/// What a region load/unload did (one scheduler frame's stats are
/// attached so callers can see whether work deferred).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegionLoadReport {
    pub region_chunks: usize,
    pub loaded: usize,
    pub unloaded: usize,
    pub deferred: usize,
}

/// THE shared path: load a region through the streaming scheduler.
/// Both the game (at runtime) and the editor (in the composition view)
/// call this exact function — there is no second implementation to
/// drift. It requests the region's chunks (so they stay loaded while
/// the region is loaded) and runs one scheduler frame at the given
/// player position.
pub fn load_region(
    scheduler: &mut StreamingScheduler,
    loader: &mut dyn ChunkLoader,
    manager: &RegionManager,
    region_name: &str,
    player_world: (f64, f64),
) -> Result<RegionLoadReport, RegionError> {
    let chunks = manager.region_chunks(region_name)?;
    if let Some(previous) = manager.active_requests.lock().unwrap().remove(region_name) {
        scheduler.release_chunks_for(region_name, &previous.iter().copied().collect::<Vec<_>>());
    }
    scheduler.request_chunks_for(region_name, &chunks);
    manager
        .active_requests
        .lock()
        .unwrap()
        .insert(region_name.to_string(), chunks.iter().copied().collect());
    let stats = scheduler.update(player_world, loader);
    Ok(RegionLoadReport {
        region_chunks: chunks.len(),
        loaded: stats.loaded,
        unloaded: stats.unloaded,
        deferred: stats.deferred,
    })
}

/// THE shared path (unload side): release a region's chunks and run one
/// scheduler frame so chunks outside the radius actually unload.
pub fn unload_region(
    scheduler: &mut StreamingScheduler,
    loader: &mut dyn ChunkLoader,
    manager: &RegionManager,
    region_name: &str,
    player_world: (f64, f64),
) -> Result<RegionLoadReport, RegionError> {
    let current_chunks = manager
        .regions
        .get(region_name)
        .map(|region| region.chunks.iter().copied().collect::<Vec<_>>());
    let mut active_requests = manager.active_requests.lock().unwrap();
    let saved_request = active_requests.remove(region_name);
    let current_chunks = match (current_chunks, saved_request.is_some()) {
        (Some(chunks), _) => chunks,
        (None, true) => Vec::new(),
        (None, false) => return Err(RegionError::NotFound(region_name.to_string())),
    };
    let chunks = saved_request.unwrap_or_else(|| current_chunks.iter().copied().collect());
    drop(active_requests);
    scheduler.release_chunks_for(region_name, &chunks.iter().copied().collect::<Vec<_>>());
    let stats = scheduler.update(player_world, loader);
    Ok(RegionLoadReport {
        region_chunks: chunks.len(),
        loaded: stats.loaded,
        unloaded: stats.unloaded,
        deferred: stats.deferred,
    })
}

/// One row of the editor's region list (data only — the panel renders it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegionListEntry {
    pub name: String,
    pub chunk_count: usize,
    pub loaded: bool,
    pub visible: bool,
    pub locked: bool,
    pub children: Vec<String>,
}

/// The world-composition editor view: which regions are loaded in the
/// editor, per-region visibility/lock flags, and the region list.
/// Loading/unloading here calls the SAME [`load_region`] /
/// [`unload_region`] the game uses.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct EditorView {
    loaded_regions: BTreeSet<String>,
    visible: HashMap<String, bool>,
    locked: HashMap<String, bool>,
}

impl EditorView {
    pub fn new() -> Self {
        Self::default()
    }

    /// Load a region in the editor (same path as the game) and mark it
    /// loaded + visible.
    pub fn load_region_in_editor(
        &mut self,
        scheduler: &mut StreamingScheduler,
        loader: &mut dyn ChunkLoader,
        manager: &RegionManager,
        region_name: &str,
        player_world: (f64, f64),
    ) -> Result<RegionLoadReport, RegionError> {
        let report = load_region(scheduler, loader, manager, region_name, player_world)?;
        self.loaded_regions.insert(region_name.to_string());
        self.visible.entry(region_name.to_string()).or_insert(true);
        Ok(report)
    }

    /// Unload a region in the editor (same path as the game).
    pub fn unload_region_in_editor(
        &mut self,
        scheduler: &mut StreamingScheduler,
        loader: &mut dyn ChunkLoader,
        manager: &RegionManager,
        region_name: &str,
        player_world: (f64, f64),
    ) -> Result<RegionLoadReport, RegionError> {
        let report = unload_region(scheduler, loader, manager, region_name, player_world)?;
        self.loaded_regions.remove(region_name);
        Ok(report)
    }

    pub fn is_loaded(&self, name: &str) -> bool {
        self.loaded_regions.contains(name)
    }

    pub fn loaded_regions(&self) -> Vec<String> {
        self.loaded_regions.iter().cloned().collect()
    }

    /// Visibility flag (checkbox in the panel). Defaults to visible.
    pub fn is_visible(&self, name: &str) -> bool {
        self.visible.get(name).copied().unwrap_or(true)
    }

    pub fn set_visible(&mut self, name: &str, visible: bool) {
        self.visible.insert(name.to_string(), visible);
    }

    /// Lock flag (checkbox in the panel): locked regions cannot be
    /// moved/edited, but can still be loaded/unloaded.
    pub fn is_locked(&self, name: &str) -> bool {
        self.locked.get(name).copied().unwrap_or(false)
    }

    pub fn set_locked(&mut self, name: &str, locked: bool) {
        self.locked.insert(name.to_string(), locked);
    }

    /// The region list as data, sorted by name.
    pub fn list_regions(&self, manager: &RegionManager) -> Vec<RegionListEntry> {
        manager
            .region_names()
            .iter()
            .map(|name| {
                let region = manager.get(name).unwrap();
                RegionListEntry {
                    name: name.clone(),
                    chunk_count: region.chunk_count(),
                    loaded: self.is_loaded(name),
                    visible: self.is_visible(name),
                    locked: self.is_locked(name),
                    children: region.children.clone(),
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use world_streaming::{InMemoryChunkLoader, StreamingScheduler};

    fn loader_for(chunks: &[ChunkId]) -> InMemoryChunkLoader {
        let mut loader = InMemoryChunkLoader::new();
        for id in chunks {
            loader.insert(*id, format!("data {id}").into_bytes());
        }
        loader
    }

    fn all_chunks() -> Vec<ChunkId> {
        let mut v = Vec::new();
        for x in -5..=5 {
            for z in -5..=5 {
                v.push(ChunkId::new(x, z));
            }
        }
        v
    }

    fn manager_with_regions() -> RegionManager {
        let mut m = RegionManager::new();
        // Town: 2x2 chunks at (0,0)-(1,1). Valley: 3x1 at (-3,0)-(-1,0).
        m.add_region(Region::from_bounds(
            "Town",
            Bounds {
                min_x: 0,
                min_z: 0,
                max_x: 1,
                max_z: 1,
            },
        ))
        .unwrap();
        m.add_region(Region::from_bounds(
            "Valley",
            Bounds {
                min_x: -3,
                min_z: 0,
                max_x: -1,
                max_z: 0,
            },
        ))
        .unwrap();
        // Valley nests inside "Northlands" (parent region, no chunks
        // of its own beyond its children).
        let mut north = Region::new("Northlands", BTreeSet::new());
        north.add_child("Valley");
        m.add_region(north).unwrap();
        m.get_mut("Valley").unwrap().parent = Some("Northlands".to_string());
        m
    }

    #[test]
    fn region_bounds_derive_from_chunks() {
        let region = Region::from_bounds(
            "Rect",
            Bounds {
                min_x: -2,
                min_z: 1,
                max_x: 0,
                max_z: 2,
            },
        );
        assert_eq!(region.chunk_count(), 6); // 3 cols (x -2..0) x 2 rows (z 1..2)
        assert_eq!(
            region.bounds(),
            Some(Bounds {
                min_x: -2,
                min_z: 1,
                max_x: 0,
                max_z: 2
            })
        );
        assert!(region.contains(&ChunkId::new(-2, 2)));
        assert!(!region.contains(&ChunkId::new(1, 1)));
        assert_eq!(region.bounds().unwrap().chunk_count(), Some(6));
    }

    #[test]
    fn region_bounds_follow_chunk_mutations_and_deserialization() {
        let original = ChunkId::new(0, 0);
        let replacement = ChunkId::new(10, 7);
        let extra = ChunkId::new(-2, 3);
        let mut region = Region::new("Mutable", [original].into_iter().collect());

        region.replace_chunks([replacement].into_iter().collect());
        assert_eq!(
            region.bounds(),
            Some(Bounds {
                min_x: 10,
                min_z: 7,
                max_x: 10,
                max_z: 7,
            })
        );
        assert!(region.insert_chunk(extra));
        assert_eq!(region.bounds(), Bounds::from_chunks(region.chunks()));
        assert!(region.remove_chunk(&replacement));
        assert_eq!(region.bounds(), Bounds::from_chunks(region.chunks()));
        region.replace_chunks(BTreeSet::new());
        assert_eq!(region.bounds(), None);

        let mut serialized =
            serde_json::to_value(Region::new("Loaded", [replacement].into_iter().collect()))
                .unwrap();
        serialized["bounds"] = serde_json::json!({
            "min_x": 0,
            "min_z": 0,
            "max_x": 0,
            "max_z": 0
        });
        let loaded: Region = serde_json::from_value(serialized).unwrap();
        assert_eq!(loaded.bounds(), Bounds::from_chunks(loaded.chunks()));
    }

    #[test]
    fn bounds_chunk_count_handles_full_i32_ranges_without_panicking() {
        let full_range = Bounds {
            min_x: i32::MIN,
            min_z: i32::MIN,
            max_x: i32::MAX,
            max_z: i32::MAX,
        };
        assert_eq!(full_range.chunk_count(), None);

        let one_axis_full_range = Bounds {
            min_x: i32::MIN,
            min_z: 7,
            max_x: i32::MAX,
            max_z: 7,
        };
        assert_eq!(
            one_axis_full_range.chunk_count(),
            usize::try_from(1u64 << 32).ok()
        );
    }

    #[test]
    fn region_manager_rejects_duplicates_and_unknowns() {
        let mut m = RegionManager::new();
        m.add_region(Region::from_bounds(
            "A",
            Bounds {
                min_x: 0,
                min_z: 0,
                max_x: 0,
                max_z: 0,
            },
        ))
        .unwrap();
        assert!(matches!(
            m.add_region(Region::from_bounds(
                "A",
                Bounds {
                    min_x: 1,
                    min_z: 1,
                    max_x: 1,
                    max_z: 1
                },
            )),
            Err(RegionError::AlreadyExists(_))
        ));
        assert!(m.region_chunks("Nope").is_err());
        assert_eq!(m.region_names(), vec!["A".to_string()]);
    }

    #[test]
    fn recursive_chunks_include_children_but_not_parents() {
        let m = manager_with_regions();
        let rec = m.region_chunks_recursive("Northlands").unwrap();
        assert_eq!(
            rec.len(),
            3,
            "Northlands has no own chunks, only Valley's 3"
        );
        assert!(rec.contains(&ChunkId::new(-3, 0)));
        let town = m.region_chunks_recursive("Town").unwrap();
        assert_eq!(town.len(), 4);
    }

    #[test]
    fn loading_a_region_loads_exactly_its_chunks() {
        let manager = manager_with_regions();
        let mut sched = StreamingScheduler::new(64.0, 0, 0, Duration::from_millis(100));
        let mut loader = loader_for(&all_chunks());
        // Player far away (chunk 5,5) with radius 0: without the region
        // request only the player's own chunk would load.
        let report =
            load_region(&mut sched, &mut loader, &manager, "Town", (320.0, 320.0)).unwrap();
        assert_eq!(report.region_chunks, 4);
        assert_eq!(report.deferred, 0);
        for id in manager.region_chunks("Town").unwrap() {
            assert!(sched.is_loaded(&id), "Town chunk {id} not loaded");
        }
        // Exactly the 4 Town chunks + the player's own chunk are loaded.
        assert_eq!(sched.loaded_count(), 5);
        assert!(
            !sched.is_loaded(&ChunkId::new(-3, 0)),
            "Valley must stay unloaded"
        );
    }

    #[test]
    fn unloading_a_region_unloads_its_chunks() {
        let manager = manager_with_regions();
        let mut sched = StreamingScheduler::new(64.0, 0, 0, Duration::from_millis(100));
        let mut loader = loader_for(&all_chunks());
        load_region(&mut sched, &mut loader, &manager, "Town", (320.0, 320.0)).unwrap();
        assert_eq!(sched.loaded_count(), 5);
        unload_region(&mut sched, &mut loader, &manager, "Town", (320.0, 320.0)).unwrap();
        for id in manager.region_chunks("Town").unwrap() {
            assert!(
                !sched.is_loaded(&id),
                "Town chunk {id} still loaded after unload"
            );
        }
        // Only the player's own chunk remains.
        assert_eq!(sched.loaded_count(), 1);
        assert!(sched.is_loaded(&ChunkId::new(5, 5)));
    }

    #[test]
    fn unloading_after_region_chunks_change_releases_previously_requested_chunks() {
        let mut manager = RegionManager::new();
        let original = ChunkId::new(0, 0);
        let replacement = ChunkId::new(1, 0);
        manager
            .add_region(Region::new("Mutable", [original].into_iter().collect()))
            .unwrap();
        let mut sched = StreamingScheduler::new(64.0, 0, 0, Duration::from_millis(100));
        let mut loader = loader_for(&all_chunks());
        load_region(&mut sched, &mut loader, &manager, "Mutable", (320.0, 320.0)).unwrap();
        assert!(sched.is_loaded(&original));
        manager
            .get_mut("Mutable")
            .unwrap()
            .replace_chunks([replacement].into_iter().collect());
        unload_region(&mut sched, &mut loader, &manager, "Mutable", (320.0, 320.0)).unwrap();
        assert!(!sched.is_loaded(&original), "old request must be released");
        assert!(!sched.is_loaded(&replacement));
    }

    #[test]
    fn unloading_after_serializing_and_removing_region_releases_saved_request() {
        let mut manager = RegionManager::new();
        let chunk = ChunkId::new(0, 0);
        manager
            .add_region(Region::new("Temporary", [chunk].into_iter().collect()))
            .unwrap();
        let mut scheduler = StreamingScheduler::new(64.0, 0, 0, Duration::from_millis(100));
        let mut loader = loader_for(&all_chunks());

        load_region(
            &mut scheduler,
            &mut loader,
            &manager,
            "Temporary",
            (320.0, 320.0),
        )
        .unwrap();
        assert!(scheduler.is_loaded(&chunk));
        let serialized = serde_json::to_vec(&manager).unwrap();
        let mut manager: RegionManager = serde_json::from_slice(&serialized).unwrap();
        assert!(manager.remove("Temporary").is_some());
        let report = unload_region(
            &mut scheduler,
            &mut loader,
            &manager,
            "Temporary",
            (320.0, 320.0),
        )
        .unwrap();

        assert_eq!(report.region_chunks, 1);
        assert!(!scheduler.is_loaded(&chunk));
        assert_eq!(scheduler.loaded_count(), 1, "only the player chunk remains");
    }

    #[test]
    fn repeated_load_replaces_recorded_requests_and_unload_is_idempotent() {
        let mut manager = RegionManager::new();
        let first = ChunkId::new(0, 0);
        let second = ChunkId::new(1, 0);
        manager
            .add_region(Region::new("Mutable", [first].into_iter().collect()))
            .unwrap();
        let mut sched = StreamingScheduler::new(64.0, 0, 0, Duration::from_millis(100));
        let mut loader = loader_for(&all_chunks());
        load_region(&mut sched, &mut loader, &manager, "Mutable", (320.0, 320.0)).unwrap();
        manager
            .get_mut("Mutable")
            .unwrap()
            .replace_chunks([second].into_iter().collect());
        load_region(&mut sched, &mut loader, &manager, "Mutable", (320.0, 320.0)).unwrap();
        unload_region(&mut sched, &mut loader, &manager, "Mutable", (320.0, 320.0)).unwrap();
        unload_region(&mut sched, &mut loader, &manager, "Mutable", (320.0, 320.0)).unwrap();
        assert!(!sched.is_loaded(&first));
        assert!(!sched.is_loaded(&second));
    }

    #[test]
    fn unloading_one_of_two_overlapping_regions_keeps_shared_chunks_loaded() {
        let shared = ChunkId::new(0, 0);
        let mut manager = RegionManager::new();
        for name in ["A", "B"] {
            manager
                .add_region(Region::new(name, [shared].into_iter().collect()))
                .unwrap();
        }
        let mut sched = StreamingScheduler::new(64.0, 0, 0, Duration::from_millis(100));
        let mut loader = loader_for(&all_chunks());

        load_region(&mut sched, &mut loader, &manager, "A", (320.0, 320.0)).unwrap();
        load_region(&mut sched, &mut loader, &manager, "B", (320.0, 320.0)).unwrap();
        assert!(sched.is_loaded(&shared));

        unload_region(&mut sched, &mut loader, &manager, "A", (320.0, 320.0)).unwrap();
        assert!(
            sched.is_loaded(&shared),
            "region B still owns the shared chunk request"
        );

        unload_region(&mut sched, &mut loader, &manager, "B", (320.0, 320.0)).unwrap();
        assert!(
            !sched.is_loaded(&shared),
            "shared chunk unloads after both regions release it"
        );
    }

    /// Game and editor load/unload through the SAME function: run the
    /// shared `load_region` from a "game" context and from the
    /// "editor" context (EditorView) and check both produce the same
    /// loaded set; then unload from the editor and confirm the game
    /// path sees the same result.
    #[test]
    fn game_and_editor_share_the_same_load_path() {
        let manager = manager_with_regions();
        let mut sched = StreamingScheduler::new(64.0, 0, 0, Duration::from_millis(100));
        let mut loader = loader_for(&all_chunks());
        let mut view = EditorView::new();

        // "Game" context: direct call to the shared function.
        load_region(&mut sched, &mut loader, &manager, "Valley", (320.0, 320.0)).unwrap();
        let game_loaded = sched.loaded_chunks();
        assert!(game_loaded.contains(&ChunkId::new(-3, 0)));
        assert_eq!(game_loaded.len(), 4); // 3 Valley + player chunk

        // "Editor" context: EditorView, which delegates to the same fn.
        view.load_region_in_editor(&mut sched, &mut loader, &manager, "Town", (320.0, 320.0))
            .unwrap();
        assert!(view.is_loaded("Town"));
        assert!(
            view.is_loaded("Valley") == false,
            "editor view only tracks what IT loaded"
        );
        assert!(sched.is_loaded(&ChunkId::new(0, 0)));
        assert!(sched.is_loaded(&ChunkId::new(-1, 0)), "Valley stays loaded");

        // Unload Valley from the editor; the shared scheduler state is
        // what the game would see — Valley chunks are gone there too.
        view.unload_region_in_editor(&mut sched, &mut loader, &manager, "Valley", (320.0, 320.0))
            .unwrap();
        assert!(!sched.is_loaded(&ChunkId::new(-3, 0)));
        assert!(
            sched.is_loaded(&ChunkId::new(0, 0)),
            "Town untouched by Valley unload"
        );
        assert!(!view.is_loaded("Valley"));
        assert!(view.is_loaded("Town"));
    }

    #[test]
    fn editor_view_visibility_lock_and_list() {
        let manager = manager_with_regions();
        let mut view = EditorView::new();
        assert!(view.is_visible("Town"), "visible by default");
        assert!(!view.is_locked("Town"), "unlocked by default");
        view.set_visible("Town", false);
        view.set_locked("Valley", true);
        let list = view.list_regions(&manager);
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].name, "Northlands"); // sorted by name
        let town = list.iter().find(|e| e.name == "Town").unwrap();
        assert_eq!(town.chunk_count, 4);
        assert!(!town.visible);
        assert!(!town.loaded);
        let valley = list.iter().find(|e| e.name == "Valley").unwrap();
        assert!(valley.locked);
        assert_eq!(valley.chunk_count, 3);
        let north = list.iter().find(|e| e.name == "Northlands").unwrap();
        assert_eq!(north.children, vec!["Valley".to_string()]);
        assert_eq!(north.chunk_count, 0);
    }
}
