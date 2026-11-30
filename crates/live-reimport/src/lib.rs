//! STANBEYOND Spark — live-reimport (Round 5, item 43)
//!
//! Live asset reimport: edit a PNG/GLB/OBJ outside the engine and
//! the engine updates it instantly — no restart, no manual re-import.
//!
//! Design (mirrors the editor's `ModWatcher` pattern, without
//! touching it): a **polling** watcher — `poll()` re-scans the
//! project asset tree and compares mtimes + lengths against its
//! last snapshot. No new watcher dependency (no `notify`): mtime
//! polling is std-only, permissively licensed by construction, and
//! works identically on Windows / Linux / Android / HTML. A
//! `notify`-based push watcher is a later phase, same as ModWatcher.
//!
//! Reimport parses the captured bytes through the [`importers`] crate's
//! public API — read-only use, this crate never edits `importers`. For
//! external-reference glTF, path-based import is accepted only if the
//! source file still matches the captured bytes. PNGs are validated by a small hand
//! parser (signature + IHDR width/height; CRC is NOT verified —
//! documented, not hidden). A corrupt replacement is a clean
//! [`ReimportError`] and the old asset is kept.

use importers::ImportedModel;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Asset kinds the watcher tracks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AssetKind {
    Png,
    Glb,
    Gltf,
    Obj,
}

impl AssetKind {
    /// Kind from a file extension (case-insensitive), or `None`
    /// for extensions this watcher does not track.
    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext.to_lowercase().as_str() {
            "png" => Some(AssetKind::Png),
            "glb" => Some(AssetKind::Glb),
            "gltf" => Some(AssetKind::Gltf),
            "obj" => Some(AssetKind::Obj),
            _ => None,
        }
    }

    pub fn from_path(path: &Path) -> Option<Self> {
        path.extension()
            .and_then(|e| e.to_str())
            .and_then(Self::from_extension)
    }
}

/// What happened to a watched file since the last poll.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeEvent {
    Created,
    Modified,
    Deleted,
}

/// One detected change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssetChange {
    pub path: PathBuf,
    pub kind: AssetKind,
    pub event: ChangeEvent,
}

/// Snapshot of one watched file (mtime as secs+nanos so it is serde-able).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct FileSnapshot {
    modified_secs: u64,
    modified_nanos: u32,
    len: u64,
}

impl FileSnapshot {
    fn from_metadata(m: &std::fs::Metadata) -> Option<Self> {
        let t = m.modified().ok()?;
        let d = t.duration_since(SystemTime::UNIX_EPOCH).ok()?;
        Some(Self {
            modified_secs: d.as_secs(),
            modified_nanos: d.subsec_nanos(),
            len: m.len(),
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ReimportError {
    #[error("cannot read {0}: {1}")]
    Io(String, #[source] std::io::Error),
    #[error("unsupported asset extension '{0}' (live-reimport tracks png/glb/gltf/obj)")]
    Unsupported(String),
    #[error("invalid PNG {0}: {1}")]
    InvalidPng(String, String),
    #[error("reimport failed for {0}: {1}")]
    ImportFailed(String, String),
    #[error("asset not tracked: {0}")]
    NotTracked(String),
    #[error("asset changed while being imported: {0}")]
    ChangedDuringImport(String),
}

/// PNG header info from the hand parser.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PngInfo {
    pub width: u32,
    pub height: u32,
}

/// A successfully reimported asset.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReimportedAsset {
    pub path: PathBuf,
    pub kind: AssetKind,
    /// Byte length of the file as reimported.
    pub byte_len: usize,
    /// Set for GLB/glTF/OBJ (the importers crate's normalised model).
    #[serde(default)]
    pub model: Option<ImportedModel>,
    /// Set for PNG.
    #[serde(default)]
    pub png: Option<PngInfo>,
}

/// Validate PNG bytes: 8-byte signature + IHDR chunk with
/// width/height. CRCs are NOT verified (documented limitation).
pub fn parse_png_info(bytes: &[u8], source_name: &str) -> Result<PngInfo, ReimportError> {
    const SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 33 {
        return Err(ReimportError::InvalidPng(
            source_name.to_string(),
            "file too short for a PNG header".to_string(),
        ));
    }
    if &bytes[0..8] != SIG {
        return Err(ReimportError::InvalidPng(
            source_name.to_string(),
            "bad PNG signature".to_string(),
        ));
    }
    // IHDR must have its specified 13-byte payload and complete framing
    // (length, type, data, CRC). CRC contents are intentionally not checked.
    if u32::from_be_bytes(bytes[8..12].try_into().unwrap()) != 13 {
        return Err(ReimportError::InvalidPng(
            source_name.to_string(),
            "IHDR chunk length must be 13".to_string(),
        ));
    }
    if &bytes[12..16] != b"IHDR" {
        return Err(ReimportError::InvalidPng(
            source_name.to_string(),
            "first chunk is not IHDR".to_string(),
        ));
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
    if width == 0 || height == 0 {
        return Err(ReimportError::InvalidPng(
            source_name.to_string(),
            "IHDR has a zero dimension".to_string(),
        ));
    }
    const MAX_PNG_DIMENSION: u32 = 0x7fff_ffff;
    if width > MAX_PNG_DIMENSION || height > MAX_PNG_DIMENSION {
        return Err(ReimportError::InvalidPng(
            source_name.to_string(),
            "IHDR dimension exceeds the PNG maximum of 2^31 - 1".to_string(),
        ));
    }
    Ok(PngInfo { width, height })
}

fn import_model_snapshot(
    path: &Path,
    kind: AssetKind,
    snapshot: &[u8],
) -> Result<ImportedModel, ReimportError> {
    let source = path.display().to_string();
    let extension = match kind {
        AssetKind::Glb => "glb",
        AssetKind::Gltf => "gltf",
        AssetKind::Obj => "obj",
        AssetKind::Png => {
            return Err(ReimportError::Unsupported("png model import".to_string()));
        }
    };
    match importers::import_bytes(snapshot, extension, &source) {
        Ok(model) => Ok(model),
        Err(raw_error) if kind == AssetKind::Gltf => {
            // JSON glTF may refer to external buffers/images. The raw-byte
            // importer cannot resolve those without a base path, so retain
            // path import as a compatibility fallback but reject a source
            // that changed between our snapshot and the import.
            let model = importers::import_file(path)
                .map_err(|error| ReimportError::ImportFailed(source.clone(), error.to_string()))?;
            let current =
                std::fs::read(path).map_err(|error| ReimportError::Io(source.clone(), error))?;
            if current != snapshot {
                return Err(ReimportError::ChangedDuringImport(source));
            }
            let _ = raw_error;
            Ok(model)
        }
        Err(error) => Err(ReimportError::ImportFailed(source, error.to_string())),
    }
}

/// Re-run the importers on one changed file (or validate a PNG).
/// This is the single reimport entry point: the editor shell calls
/// it for every [`AssetChange`] with event Created/Modified.
pub fn reimport_file(path: &Path) -> Result<ReimportedAsset, ReimportError> {
    let kind = AssetKind::from_path(path).ok_or_else(|| {
        ReimportError::Unsupported(
            path.extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_string(),
        )
    })?;
    let bytes =
        std::fs::read(path).map_err(|e| ReimportError::Io(path.display().to_string(), e))?;
    match kind {
        AssetKind::Png => {
            let png = parse_png_info(&bytes, &path.display().to_string())?;
            Ok(ReimportedAsset {
                path: path.to_path_buf(),
                kind,
                byte_len: bytes.len(),
                model: None,
                png: Some(png),
            })
        }
        AssetKind::Glb | AssetKind::Gltf | AssetKind::Obj => {
            let model = import_model_snapshot(path, kind, &bytes)?;
            Ok(ReimportedAsset {
                path: path.to_path_buf(),
                kind,
                byte_len: bytes.len(),
                model: Some(model),
                png: None,
            })
        }
    }
}

/// Polling watcher over a project asset root. Mirrors the editor
/// `ModWatcher` pattern: `poll()` re-scans and diffs against the
/// last snapshot; unchanged files produce no events.
#[derive(Debug)]
pub struct AssetWatcher {
    root: PathBuf,
    snapshots: HashMap<PathBuf, FileSnapshot>,
}

impl AssetWatcher {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            snapshots: HashMap::new(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn status(&self) -> &'static str {
        "polling (mtime + length rescan on poll); notify-based live watcher not yet wired"
    }

    /// Number of files currently tracked.
    pub fn tracked_count(&self) -> usize {
        self.snapshots.len()
    }

    /// Re-scan the root and return the changes since the last poll.
    /// First poll after construction reports every existing asset
    /// file as `Created` (the initial baseline); later polls report
    /// only real changes. Results are sorted by path for determinism.
    pub fn poll(&mut self) -> Vec<AssetChange> {
        self.poll_with_scan(scan_tree(&self.root))
    }

    fn poll_with_scan(&mut self, scan: ScanResult) -> Vec<AssetChange> {
        let mut current = scan.snapshots;
        // Do not infer deletion from absence in a portion we could not read.
        // The root marker protects every previous snapshot.
        for (path, snapshot) in &self.snapshots {
            if scan
                .unreadable
                .iter()
                .any(|prefix| prefix == Path::new(".") || path.starts_with(prefix))
            {
                current.entry(path.clone()).or_insert(*snapshot);
            }
        }
        let mut changes: Vec<AssetChange> = Vec::new();
        let mut changed_paths = Vec::new();
        for (path, snap) in &current {
            if self.snapshots.get(path).map_or(true, |old| old != snap) {
                changed_paths.push(path.clone());
            }
            let kind = match AssetKind::from_path(path) {
                Some(k) => k,
                None => continue,
            };
            match self.snapshots.get(path) {
                None => changes.push(AssetChange {
                    path: path.clone(),
                    kind,
                    event: ChangeEvent::Created,
                }),
                Some(old) if old != snap => changes.push(AssetChange {
                    path: path.clone(),
                    kind,
                    event: ChangeEvent::Modified,
                }),
                _ => {}
            }
        }
        for path in self.snapshots.keys() {
            if !current.contains_key(path) {
                changed_paths.push(path.clone());
                if let Some(kind) = AssetKind::from_path(path) {
                    changes.push(AssetChange {
                        path: path.clone(),
                        kind,
                        event: ChangeEvent::Deleted,
                    });
                }
            }
        }
        // External glTF sidecars are dependencies, not models: a changed
        // sidecar refreshes its dependent .gltf (and .bin stays unreported).
        let dependencies = gltf_sidecar_dependencies(&current, &self.root);
        for changed_sidecar in changed_paths {
            for gltf in dependencies
                .iter()
                .filter_map(|(gltf, sidecars)| sidecars.contains(&changed_sidecar).then_some(gltf))
            {
                if self.snapshots.contains_key(gltf)
                    && !changes.iter().any(|change| change.path == *gltf)
                {
                    changes.push(AssetChange {
                        path: gltf.clone(),
                        kind: AssetKind::Gltf,
                        event: ChangeEvent::Modified,
                    });
                }
            }
        }
        self.snapshots = current;
        changes.sort_by(|a, b| a.path.cmp(&b.path));
        changes
    }
}

#[derive(Debug, Default)]
struct ScanResult {
    snapshots: HashMap<PathBuf, FileSnapshot>,
    unreadable: Vec<PathBuf>,
}

/// Recursive scan of asset files under `root` (std-only, no
/// `walkdir` dependency). Unreadable portions are recorded so poll
/// can retain their previous snapshots instead of reporting deletions.
fn scan_tree(root: &Path) -> ScanResult {
    let mut out = ScanResult::default();
    scan_dir(root, &mut out);
    // External glTF dependencies can use any URI filename extension.
    // Include those paths in the snapshot so their edits and deletions
    // can trigger a reimport of the referencing document.
    let dependencies = gltf_sidecar_dependencies(&out.snapshots, root);
    for sidecar in dependencies.values().flatten() {
        if out.snapshots.contains_key(sidecar) {
            continue;
        }
        match std::fs::metadata(sidecar) {
            Ok(metadata) => match FileSnapshot::from_metadata(&metadata) {
                Some(snapshot) => {
                    out.snapshots.insert(sidecar.clone(), snapshot);
                }
                None => out.unreadable.push(sidecar.clone()),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => out.unreadable.push(sidecar.clone()),
        }
    }
    out
}

/// Map each tracked glTF file to its local external buffer and image paths.
/// Keep missing sidecars in the map so their deletion also refreshes the model.
fn gltf_sidecar_dependencies(
    snapshots: &HashMap<PathBuf, FileSnapshot>,
    root: &Path,
) -> HashMap<PathBuf, Vec<PathBuf>> {
    let mut dependencies = HashMap::new();
    for path in snapshots
        .keys()
        .filter(|path| AssetKind::from_path(path) == Some(AssetKind::Gltf))
    {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let mut referenced =
            importers::external_gltf_buffer_paths(path, &bytes).unwrap_or_default();
        referenced.extend(importers::external_gltf_image_paths(path, &bytes).unwrap_or_default());
        referenced.retain(|sidecar| sidecar.starts_with(root));
        if !referenced.is_empty() {
            dependencies.insert(path.clone(), referenced);
        }
    }
    dependencies
}

fn scan_dir(dir: &Path, out: &mut ScanResult) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(_) => {
            out.unreadable.push(dir.to_path_buf());
            return;
        }
    };
    for result in entries {
        let Ok(entry) = result else {
            // The failed item has no recoverable path; protect this directory.
            out.unreadable.push(dir.to_path_buf());
            continue;
        };
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            out.unreadable.push(path);
            continue;
        };
        if ft.is_dir() {
            scan_dir(&path, out);
        } else if ft.is_file() {
            let is_external_buffer = path.extension().and_then(|ext| ext.to_str()) == Some("bin");
            if AssetKind::from_path(&path).is_none() && !is_external_buffer {
                continue;
            }
            match std::fs::metadata(&path)
                .ok()
                .and_then(|m| FileSnapshot::from_metadata(&m))
            {
                Some(snap) => {
                    out.snapshots.insert(path, snap);
                }
                None => out.unreadable.push(path),
            }
        }
    }
}

/// The live asset store: current reimported asset per path.
///
/// `apply` is the editor-shell loop: for each change from
/// [`AssetWatcher::poll`], Created/Modified reimports and replaces
/// the stored asset on success; on failure it returns the clean
/// error AND keeps the old asset (the game keeps rendering the last
/// good version). Deleted removes the stored asset.
#[derive(Debug, Default)]
pub struct AssetStore {
    assets: HashMap<PathBuf, ReimportedAsset>,
}

impl AssetStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, path: &Path) -> Option<&ReimportedAsset> {
        self.assets.get(path)
    }

    pub fn len(&self) -> usize {
        self.assets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.assets.is_empty()
    }

    /// Apply one watcher change. Returns the new asset on a
    /// successful reimport, `None` for a deletion (or a no-op).
    /// A failed reimport returns `Err` and the old asset stays.
    pub fn apply(
        &mut self,
        change: &AssetChange,
    ) -> Result<Option<ReimportedAsset>, ReimportError> {
        match change.event {
            ChangeEvent::Deleted => {
                self.assets.remove(&change.path);
                Ok(None)
            }
            ChangeEvent::Created | ChangeEvent::Modified => {
                let fresh = reimport_file(&change.path)?;
                self.assets.insert(change.path.clone(), fresh.clone());
                Ok(Some(fresh))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn tmp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "stanbeyond-live-reimport-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Minimal valid PNG bytes (signature + IHDR, 2x3). CRCs are
    /// deliberately zero — the parser does not verify them.
    fn png_bytes(width: u32, height: u32) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        b.extend_from_slice(&13u32.to_be_bytes()); // IHDR length
        b.extend_from_slice(b"IHDR");
        b.extend_from_slice(&width.to_be_bytes());
        b.extend_from_slice(&height.to_be_bytes());
        b.extend_from_slice(&[8, 2, 0, 0, 0]); // bit depth, colour, comp, filter, interlace
        b.extend_from_slice(&[0, 0, 0, 0]); // CRC (ignored)
        b
    }

    const PNG_GRAY_OPAQUE: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 104, 104, 104, 248,
        15, 0, 5, 132, 2, 128, 140, 205, 102, 38, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    const PNG_WHITE_HALF_ALPHA: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 248, 255, 255, 127,
        3, 0, 9, 124, 3, 126, 78, 187, 27, 93, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];

    /// Minimal valid GLB (JSON chunk only), copied in shape from the
    /// importers crate's own fixture: one triangle mesh.
    fn minimal_glb_bytes() -> Vec<u8> {
        let json = serde_json::json!({
            "asset": {"version": "2.0", "generator": "live-reimport-test"},
            "scene": 0,
            "scenes": [{"nodes": [0], "name": "TestScene"}],
            "nodes": [{"mesh": 0, "name": "CubeNode"}],
            "meshes": [{"name": "Cube", "primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}],
            "materials": [{"name": "RedMat"}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "max": [1,1,1], "min": [0,0,0]},
                {"bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR"}
            ],
            "bufferViews": [
                {"buffer": 0, "byteLength": 36},
                {"buffer": 0, "byteOffset": 36, "byteLength": 6}
            ],
            "buffers": [{"byteLength": 42}]
        });
        let mut padded = serde_json::to_vec(&json).unwrap();
        while padded.len() % 4 != 0 {
            padded.push(b' ');
        }
        let mut bin: Vec<u8> = Vec::new();
        for v in [0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
        for i in [0u16, 1, 2] {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let total = 12 + 8 + padded.len() as u32 + 8 + bin.len() as u32;
        let mut out = Vec::with_capacity(total as usize);
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&total.to_le_bytes());
        out.extend_from_slice(&(padded.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
        out.extend_from_slice(&padded);
        out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x004E_4942u32.to_le_bytes());
        out.extend_from_slice(&bin);
        out
    }

    fn write(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let mut f = std::fs::File::create(path).unwrap();
        f.write_all(bytes).unwrap();
        f.sync_all().unwrap();
    }

    /// Bump a file's mtime reliably: rewrite + set a later mtime via
    /// a small sleep-free trick — rewrite with different content and
    /// length so mtime+length both change.
    fn rewrite(path: &Path, bytes: &[u8]) {
        // Ensure the mtime actually advances even on coarse filesystems.
        std::thread::sleep(std::time::Duration::from_millis(5));
        write(path, bytes);
    }

    #[test]
    fn mtime_change_is_detected() {
        let root = tmp_root("mtime");
        let p = root.join("assets").join("sprite.png");
        write(&p, &png_bytes(2, 3));
        let mut watcher = AssetWatcher::new(&root);
        let first = watcher.poll();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].event, ChangeEvent::Created);
        // Unchanged: no event.
        assert!(watcher.poll().is_empty());
        // Changed: Modified.
        rewrite(&p, &png_bytes(4, 5));
        let changes = watcher.poll();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].event, ChangeEvent::Modified);
        assert_eq!(changes[0].kind, AssetKind::Png);
        assert_eq!(changes[0].path, p);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn unchanged_file_produces_no_event() {
        let root = tmp_root("unchanged");
        write(&root.join("a.png"), &png_bytes(1, 1));
        write(&root.join("b.glb"), &minimal_glb_bytes());
        write(&root.join("notes.txt"), b"not an asset");
        let mut watcher = AssetWatcher::new(&root);
        assert_eq!(
            watcher.poll().len(),
            2,
            "only png+glb are tracked, not .txt"
        );
        assert!(watcher.poll().is_empty());
        assert!(watcher.poll().is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn deleted_file_is_reported() {
        let root = tmp_root("deleted");
        let p = root.join("gone.obj");
        write(&p, b"o Box\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n");
        let mut watcher = AssetWatcher::new(&root);
        assert_eq!(watcher.poll().len(), 1);
        std::fs::remove_file(&p).unwrap();
        let changes = watcher.poll();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].event, ChangeEvent::Deleted);
        assert_eq!(changes[0].kind, AssetKind::Obj);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn unreadable_subdirectory_preserves_its_prior_snapshot() {
        let root = PathBuf::from("/virtual/assets");
        let kept = root.join("private/kept.png");
        let gone = root.join("gone.png");
        let snapshot = FileSnapshot {
            modified_secs: 1,
            modified_nanos: 2,
            len: 3,
        };
        let mut watcher = AssetWatcher::new(&root);
        let initial = ScanResult {
            snapshots: [(kept.clone(), snapshot), (gone.clone(), snapshot)]
                .into_iter()
                .collect(),
            unreadable: Vec::new(),
        };
        assert_eq!(watcher.poll_with_scan(initial).len(), 2);

        let next = watcher.poll_with_scan(ScanResult {
            snapshots: HashMap::new(),
            unreadable: vec![root.join("private")],
        });
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].path, gone);
        assert_eq!(next[0].event, ChangeEvent::Deleted);
        assert_eq!(watcher.tracked_count(), 1);
        assert!(watcher.snapshots.contains_key(&kept));
    }

    #[test]
    fn unreadable_root_preserves_all_prior_snapshots_without_deletions() {
        let root = PathBuf::from("/virtual/assets");
        let path = root.join("kept.png");
        let snapshot = FileSnapshot {
            modified_secs: 1,
            modified_nanos: 2,
            len: 3,
        };
        let mut watcher = AssetWatcher::new(&root);
        watcher.poll_with_scan(ScanResult {
            snapshots: [(path.clone(), snapshot)].into_iter().collect(),
            unreadable: Vec::new(),
        });

        let changes = watcher.poll_with_scan(ScanResult {
            snapshots: HashMap::new(),
            unreadable: vec![root],
        });
        assert!(changes.is_empty());
        assert_eq!(watcher.tracked_count(), 1);
        assert!(watcher.snapshots.contains_key(&path));
    }

    #[test]
    fn removed_root_reports_deleted_assets() {
        let root = tmp_root("removed_root");
        let path = root.join("gone.png");
        write(&path, &png_bytes(1, 1));
        let mut watcher = AssetWatcher::new(&root);
        assert_eq!(watcher.poll().len(), 1);

        std::fs::remove_dir_all(&root).unwrap();
        let changes = watcher.poll();

        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].path, path);
        assert_eq!(changes[0].event, ChangeEvent::Deleted);
        assert_eq!(watcher.tracked_count(), 0);
    }

    #[test]
    fn changed_file_triggers_reimport_with_new_bytes() {
        // Headless end-to-end: watcher -> store.apply -> new bytes.
        let root = tmp_root("e2e");
        let p = root.join("sprite.png");
        write(&p, &png_bytes(2, 3));
        let mut watcher = AssetWatcher::new(&root);
        let mut store = AssetStore::new();
        for c in watcher.poll() {
            store.apply(&c).unwrap();
        }
        let first = store.get(&p).unwrap();
        assert_eq!(
            first.png,
            Some(PngInfo {
                width: 2,
                height: 3
            })
        );
        let first_bytes = png_bytes(2, 3);
        rewrite(&p, &png_bytes(10, 20));
        let changes = watcher.poll();
        assert_eq!(changes.len(), 1);
        let fresh = store.apply(&changes[0]).unwrap().expect("reimported asset");
        assert_eq!(
            fresh.png,
            Some(PngInfo {
                width: 10,
                height: 20
            })
        );
        // The new file's bytes differ from the old file's bytes
        // (same length here — PNG headers are fixed-size — so
        // compare content, not length).
        assert_ne!(
            std::fs::read(&p).unwrap(),
            first_bytes,
            "new bytes differ from old"
        );
        assert_eq!(
            store.get(&p).unwrap().png,
            Some(PngInfo {
                width: 10,
                height: 20
            })
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn reimported_glb_validates_via_importers() {
        let root = tmp_root("glb");
        let p = root.join("cube.glb");
        write(&p, &minimal_glb_bytes());
        let asset = reimport_file(&p).unwrap();
        assert_eq!(asset.kind, AssetKind::Glb);
        let model = asset.model.expect("GLB must yield an ImportedModel");
        assert_eq!(model.mesh_count, 1);
        assert_eq!(model.vertex_count, 3);
        assert_eq!(model.triangle_count, 1);
        assert!(model.mesh_info.is_some());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn external_bin_change_reimports_dependent_gltf_only() {
        let root = tmp_root("external-bin");
        let gltf_path = root.join("mesh.gltf");
        let bin_path = root.join("mesh.bin");
        let document = serde_json::json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0}],
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3", "max": [1,1,1], "min": [0,0,0]},
                {"bufferView": 1, "componentType": 5123, "count": 12, "type": "SCALAR"}
            ],
            "bufferViews": [
                {"buffer": 0, "byteLength": 48},
                {"buffer": 0, "byteOffset": 48, "byteLength": 24}
            ],
            "buffers": [{"uri": "mesh.bin", "byteLength": 72}]
        });
        write(&gltf_path, &serde_json::to_vec(&document).unwrap());
        let make_buffer = |reverse_base_winding: bool| {
            let mut bytes = Vec::new();
            for value in [
                0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0,
            ] {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
            let indices: [u16; 12] = if reverse_base_winding {
                [0, 1, 2, 0, 1, 3, 0, 3, 2, 1, 2, 3]
            } else {
                [0, 2, 1, 0, 1, 3, 0, 3, 2, 1, 2, 3]
            };
            for index in indices {
                bytes.extend_from_slice(&index.to_le_bytes());
            }
            bytes
        };
        write(&bin_path, &make_buffer(false));
        let mut watcher = AssetWatcher::new(&root);
        let mut store = AssetStore::new();
        let created = watcher.poll();
        assert_eq!(created.len(), 1);
        assert_eq!(created[0].path, gltf_path);
        store.apply(&created[0]).unwrap();
        let old_model = store.get(&gltf_path).unwrap().model.clone().unwrap();
        assert!(old_model.mesh_info.as_ref().unwrap().is_convex);

        rewrite(&bin_path, &make_buffer(true));
        let changes = watcher.poll();
        assert_eq!(changes.len(), 1, "only the dependent glTF is reported");
        assert_eq!(changes[0].path, gltf_path);
        assert_eq!(changes[0].kind, AssetKind::Gltf);
        assert_eq!(changes[0].event, ChangeEvent::Modified);
        assert!(!changes.iter().any(|change| change.path == bin_path));
        store.apply(&changes[0]).unwrap();
        let refreshed = store.get(&gltf_path).unwrap().model.as_ref().unwrap();
        assert!(
            !refreshed.mesh_info.as_ref().unwrap().is_convex,
            "the reimported model reflects the changed external index data"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn external_png_change_reimports_dependent_gltf_image() {
        let root = tmp_root("external-image");
        let gltf_path = root.join("scene.gltf");
        let image_path = root.join("texture.png");
        let document = serde_json::json!({
            "asset": {"version": "2.0"},
            "images": [{"uri": "texture.png"}],
            "textures": [{"source": 0}],
            "materials": [{
                "pbrMetallicRoughness": {"baseColorTexture": {"index": 0}}
            }]
        });
        write(&gltf_path, &serde_json::to_vec(&document).unwrap());
        write(&image_path, PNG_GRAY_OPAQUE);

        let mut watcher = AssetWatcher::new(&root);
        let mut store = AssetStore::new();
        for change in watcher.poll() {
            store.apply(&change).unwrap();
        }
        assert_eq!(
            store
                .get(&gltf_path)
                .unwrap()
                .model
                .as_ref()
                .unwrap()
                .images[0]
                .rgba8,
            [128, 128, 128, 255]
        );

        rewrite(&image_path, PNG_WHITE_HALF_ALPHA);
        let changes = watcher.poll();
        assert!(changes.iter().any(|change| {
            change.path == image_path
                && change.kind == AssetKind::Png
                && change.event == ChangeEvent::Modified
        }));
        assert!(changes.iter().any(|change| {
            change.path == gltf_path
                && change.kind == AssetKind::Gltf
                && change.event == ChangeEvent::Modified
        }));
        for change in &changes {
            store.apply(change).unwrap();
        }
        assert_eq!(
            store
                .get(&gltf_path)
                .unwrap()
                .model
                .as_ref()
                .unwrap()
                .images[0]
                .rgba8,
            [255, 255, 255, 128]
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn non_bin_external_buffer_change_reimports_dependent_gltf() {
        let root = tmp_root("external-buffer-custom-extension");
        let gltf_path = root.join("scene.gltf");
        let buffer_path = root.join("mesh.buffer");
        let document = serde_json::json!({
            "asset": {"version": "2.0"},
            "buffers": [{"uri": "mesh.buffer", "byteLength": 4}]
        });
        write(&gltf_path, &serde_json::to_vec(&document).unwrap());
        write(&buffer_path, b"data");

        let mut watcher = AssetWatcher::new(&root);
        assert_eq!(watcher.poll().len(), 1, "only the glTF is an asset event");
        rewrite(&buffer_path, b"new-data");

        let changes = watcher.poll();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].path, gltf_path);
        assert_eq!(changes[0].kind, AssetKind::Gltf);
        assert_eq!(changes[0].event, ChangeEvent::Modified);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn deleted_external_buffer_reimports_dependent_gltf_only() {
        let root = tmp_root("deleted-external-buffer");
        let gltf_path = root.join("scene.gltf");
        let buffer_path = root.join("mesh.custom");
        let document = serde_json::json!({
            "asset": {"version": "2.0"},
            "buffers": [{"uri": "mesh.custom", "byteLength": 4}]
        });
        write(&gltf_path, &serde_json::to_vec(&document).unwrap());
        write(&buffer_path, b"data");

        let mut watcher = AssetWatcher::new(&root);
        let initial = watcher.poll();
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0].path, gltf_path);
        std::fs::remove_file(&buffer_path).unwrap();

        let changes = watcher.poll();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].path, gltf_path);
        assert_eq!(changes[0].kind, AssetKind::Gltf);
        assert_eq!(changes[0].event, ChangeEvent::Modified);
        assert!(!changes.iter().any(|change| change.path == buffer_path));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn imported_model_matches_the_bytes_captured_for_this_reimport() {
        let root = tmp_root("snapshot-consistency");
        let path = root.join("asset.obj");
        let snapshot = b"o Captured Version\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n";
        write(
            &path,
            b"o On Disk Version\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n",
        );

        let model = import_model_snapshot(&path, AssetKind::Obj, snapshot).unwrap();
        assert_eq!(model.name, "Captured Version");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn reimported_obj_validates_via_importers() {
        let root = tmp_root("obj");
        let p = root.join("cube.obj");
        write(
            &p,
            b"o Cube\nv 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nf 1 2 3\nf 1 3 4\n",
        );
        let asset = reimport_file(&p).unwrap();
        let model = asset.model.unwrap();
        assert_eq!(model.vertex_count, 4);
        assert_eq!(model.triangle_count, 2);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn corrupt_replacement_reports_clean_error_and_keeps_old_asset() {
        let root = tmp_root("corrupt");
        let p = root.join("cube.glb");
        write(&p, &minimal_glb_bytes());
        let mut watcher = AssetWatcher::new(&root);
        let mut store = AssetStore::new();
        for c in watcher.poll() {
            store.apply(&c).unwrap();
        }
        assert_eq!(
            store.get(&p).unwrap().model.as_ref().unwrap().vertex_count,
            3
        );
        // Replace with garbage, same extension.
        rewrite(&p, b"this is not a glb at all");
        let changes = watcher.poll();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].event, ChangeEvent::Modified);
        let err = store
            .apply(&changes[0])
            .expect_err("corrupt file must fail cleanly");
        assert!(
            err.to_string().contains("cube.glb"),
            "error names the file: {err}"
        );
        // Old asset is untouched.
        let kept = store.get(&p).expect("old asset must be kept");
        assert_eq!(kept.model.as_ref().unwrap().vertex_count, 3);
        assert_eq!(kept.byte_len, minimal_glb_bytes().len());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn corrupt_png_replacement_keeps_old_png() {
        let root = tmp_root("corrupt-png");
        let p = root.join("sprite.png");
        write(&p, &png_bytes(2, 3));
        let mut store = AssetStore::new();
        store
            .apply(&AssetChange {
                path: p.clone(),
                kind: AssetKind::Png,
                event: ChangeEvent::Created,
            })
            .unwrap();
        write(&p, b"not a png");
        let err = store
            .apply(&AssetChange {
                path: p.clone(),
                kind: AssetKind::Png,
                event: ChangeEvent::Modified,
            })
            .expect_err("bad PNG must fail");
        assert!(matches!(err, ReimportError::InvalidPng(..)));
        assert_eq!(
            store.get(&p).unwrap().png,
            Some(PngInfo {
                width: 2,
                height: 3
            })
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn unsupported_extension_is_a_clean_error() {
        let root = tmp_root("unsupported");
        let p = root.join("model.blend");
        write(&p, b"BLENDER");
        assert!(matches!(
            reimport_file(&p),
            Err(ReimportError::Unsupported(_))
        ));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn watcher_status_names_the_polling_implementation() {
        assert!(AssetWatcher::new("/tmp").status().contains("polling"));
    }

    #[test]
    fn png_parser_requires_exact_ihdr_length_and_complete_chunk_framing() {
        let mut wrong_length = png_bytes(2, 3);
        wrong_length[11] = 12;
        assert!(parse_png_info(&wrong_length, "bad.png").is_err());
        for len in [24, 32] {
            let mut truncated = png_bytes(2, 3);
            truncated.truncate(len);
            assert!(parse_png_info(&truncated, "short.png").is_err());
        }
        assert_eq!(parse_png_info(&png_bytes(2, 3), "ok.png").unwrap().width, 2);
    }

    #[test]
    fn png_parser_rejects_dimensions_above_the_format_limit() {
        assert!(matches!(
            parse_png_info(&png_bytes(0x8000_0000, 1), "wide.png"),
            Err(ReimportError::InvalidPng(..))
        ));
        assert!(matches!(
            parse_png_info(&png_bytes(1, 0x8000_0000), "tall.png"),
            Err(ReimportError::InvalidPng(..))
        ));
        assert!(parse_png_info(&png_bytes(0x7fff_ffff, 1), "edge.png").is_ok());
    }
}
