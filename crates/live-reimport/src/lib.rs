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
//! Reimport re-runs the [`importers`] crate's public API
//! (`import_file`) on the changed file — read-only use, this crate
//! never edits `importers`. PNGs are validated by a small hand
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
    if bytes.len() < 24 {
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
    // Chunk: length (4 BE) at 8, type (4) at 12, data at 16.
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
    Ok(PngInfo { width, height })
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
    let bytes = std::fs::read(path).map_err(|e| {
        ReimportError::Io(path.display().to_string(), e)
    })?;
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
            let model = importers::import_file(path).map_err(|e| {
                ReimportError::ImportFailed(path.display().to_string(), e.to_string())
            })?;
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
        let current = scan_tree(&self.root);
        let mut changes: Vec<AssetChange> = Vec::new();
        for (path, snap) in &current {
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
                if let Some(kind) = AssetKind::from_path(path) {
                    changes.push(AssetChange {
                        path: path.clone(),
                        kind,
                        event: ChangeEvent::Deleted,
                    });
                }
            }
        }
        self.snapshots = current;
        changes.sort_by(|a, b| a.path.cmp(&b.path));
        changes
    }
}

/// Recursive scan of asset files under `root` (std-only, no
/// `walkdir` dependency). Unreadable directories are skipped, not
/// fatal — the watcher must never crash the editor.
fn scan_tree(root: &Path) -> HashMap<PathBuf, FileSnapshot> {
    let mut out = HashMap::new();
    scan_dir(root, &mut out);
    out
}

fn scan_dir(dir: &Path, out: &mut HashMap<PathBuf, FileSnapshot>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            scan_dir(&path, out);
        } else if ft.is_file() {
            if AssetKind::from_path(&path).is_none() {
                continue;
            }
            if let Ok(m) = std::fs::metadata(&path) {
                if let Some(snap) = FileSnapshot::from_metadata(&m) {
                    out.insert(path, snap);
                }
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
        let dir = std::env::temp_dir().join(format!("stanbeyond-live-reimport-{name}-{}", std::process::id()));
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
        assert_eq!(watcher.poll().len(), 2, "only png+glb are tracked, not .txt");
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
        assert_eq!(first.png, Some(PngInfo { width: 2, height: 3 }));
        let first_bytes = png_bytes(2, 3);
        rewrite(&p, &png_bytes(10, 20));
        let changes = watcher.poll();
        assert_eq!(changes.len(), 1);
        let fresh = store.apply(&changes[0]).unwrap().expect("reimported asset");
        assert_eq!(fresh.png, Some(PngInfo { width: 10, height: 20 }));
        // The new file's bytes differ from the old file's bytes
        // (same length here — PNG headers are fixed-size — so
        // compare content, not length).
        assert_ne!(std::fs::read(&p).unwrap(), first_bytes, "new bytes differ from old");
        assert_eq!(store.get(&p).unwrap().png, Some(PngInfo { width: 10, height: 20 }));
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
        assert_eq!(store.get(&p).unwrap().model.as_ref().unwrap().vertex_count, 3);
        // Replace with garbage, same extension.
        rewrite(&p, b"this is not a glb at all");
        let changes = watcher.poll();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].event, ChangeEvent::Modified);
        let err = store.apply(&changes[0]).expect_err("corrupt file must fail cleanly");
        assert!(err.to_string().contains("cube.glb"), "error names the file: {err}");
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
        assert_eq!(store.get(&p).unwrap().png, Some(PngInfo { width: 2, height: 3 }));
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
}
