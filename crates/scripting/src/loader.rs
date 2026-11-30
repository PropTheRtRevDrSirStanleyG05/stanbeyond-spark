//! Script loader: auto-detects scripts in a `scripts/` folder
//! (engine install or per-project), lists them, and runs them through
//! the same [`ScriptEngine`] / Basic transpiler as everything else.
//!
//! Layout:
//! ```text
//! scripts/
//!   hello.lua                 -- Lua, runs as-is, hot-reloadable
//!   counter.sb                -- STANBEYOND Basic (.sb), transpiled to Lua, then run
//!   counter.manifest.json     -- optional manifest for counter.sb (same stem)
//!   plugin.wasm               -- sandboxed WASI plugin, same engine API
//!   levels/
//!     intro.lua               -- subfolders are scanned recursively
//! ```
//!
//! * Language is picked by extension: `.lua` -> Lua, `.sb` ->
//!   STANBEYOND Basic, `.wasm` -> sandboxed WASI plugin. (`.sb` is
//!   the one documented extension for Basic; `.bas` is not accepted,
//!   so there is exactly one way to write a Basic script. Note:
//!   engine-core's `mods.rs` doc comment says `.basic`; the loader
//!   documents and accepts `.sb`.)
//! * Load order is alphabetical by relative path (`counter.sb` before
//!   `hello.lua`, `levels/intro.lua` after both). There is no
//!   priority file and no ordering metadata in v0.1 — rename files
//!   to control order.
//! * Hot-reload: Lua and Basic scripts are hot-reloadable —
//!   [`reload_changed`](ScriptLoader::reload_changed) re-scans and
//!   re-runs only scripts whose bytes changed since their last run,
//!   and [`reload_script`](ScriptLoader::reload_script) re-runs one
//!   script by name. Reload re-executes the file in the SAME engine
//!   state (same Lua globals, same scene): it redefines functions
//!   and re-runs top-level code, it does not undo previous runs.
//!   Wasm plugins reload the same way (re-instantiated, `on_start`
//!   runs again). See the crate README for the full hot-reload
//!   contract.
//! * An optional manifest JSON sits alongside a script:
//!   `<stem>.manifest.json`, using the shared
//!   [`engine_core::mods::ModManifest`] shape (name, version,
//!   `engine_version`, kind `"script"`, source matching the script's
//!   language (`"lua"` for `.lua`, `"basic"` for `.sb`, `"wasm"` for
//!   `.wasm`), optional `enabled` and `description`). A present manifest is respected:
//!   its name/version are what the editor shows, `enabled: false`
//!   keeps the script listed but never run, and an
//!   engine-version mismatch (major.minor must match the engine)
//!   or a malformed manifest fails cleanly — the script is listed
//!   with the reason and never runs.
//! * Enable/disable is per script: the manifest's `enabled` field,
//!   overridable at runtime with [`ScriptLoader::set_enabled`]
//!   (the editor's checkbox). A disabled script is listed but never
//!   run.
//! * Live detection is polling-based in v0.1: the editor calls
//!   [`ScriptLoader::refresh`] (on a timer or on focus) and gets the
//!   added / removed / modified scripts since the last scan. A
//!   `notify`-based file watcher can replace the poll later; the
//!   loader API does not change.
//!
//! Scripts run through the same Lua globals as any other script —
//! there is no separate execution path and no extra privilege.

use engine_core::mods::{ModKind, ModManifest, ModSource};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::basic::transpile;
use crate::{ScriptEngine, ScriptError};

/// Canonical extension for STANBEYOND Basic script files.
pub const BASIC_EXTENSION: &str = "sb";
/// Extension for Lua script files.
pub const LUA_EXTENSION: &str = "lua";
/// Extension for sandboxed WASI plugin files.
pub const WASM_EXTENSION: &str = "wasm";
/// Manifest suffix: a script `hero.sb` looks for `hero.manifest.json`.
pub const MANIFEST_SUFFIX: &str = ".manifest.json";

/// Language of a detected script, by file extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScriptLanguage {
    Lua,
    Basic,
    Wasm,
}

impl ScriptLanguage {
    /// Language for a file extension (`"lua"` / `"sb"` / `"wasm"`), or `None`.
    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext.to_ascii_lowercase().as_str() {
            LUA_EXTENSION => Some(ScriptLanguage::Lua),
            BASIC_EXTENSION => Some(ScriptLanguage::Basic),
            WASM_EXTENSION => Some(ScriptLanguage::Wasm),
            _ => None,
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            ScriptLanguage::Lua => LUA_EXTENSION,
            ScriptLanguage::Basic => BASIC_EXTENSION,
            ScriptLanguage::Wasm => WASM_EXTENSION,
        }
    }

    /// The `ModSource` a manifest for this language must declare.
    pub fn expected_source(self) -> ModSource {
        match self {
            ScriptLanguage::Lua => ModSource::Lua,
            ScriptLanguage::Basic => ModSource::Basic,
            ScriptLanguage::Wasm => ModSource::Wasm,
        }
    }
}

/// One detected script in a `scripts/` folder.
#[derive(Debug, Clone)]
pub struct ScriptEntry {
    /// File stem, e.g. `"hero"` for `hero.sb`. Unique per folder in
    /// practice; see [`ScriptLoader::set_enabled`].
    pub name: String,
    /// Absolute path to the script file.
    pub path: PathBuf,
    /// Path relative to the scripts folder, e.g. `levels/intro.lua`.
    /// This is the load-order key and the stable identity.
    pub relative_path: PathBuf,
    pub language: ScriptLanguage,
    /// From the manifest's `enabled` (default true), overridable at
    /// runtime. A disabled script is listed but never run.
    pub enabled: bool,
    /// Parsed manifest, if `<stem>.manifest.json` exists and parses.
    pub manifest: Option<ModManifest>,
    /// Path to the manifest file, if one exists.
    pub manifest_path: Option<PathBuf>,
    /// Why the manifest could not be used, if it exists but is bad
    /// (malformed JSON, wrong kind/source, incompatible engine).
    /// A script with a manifest error is listed and never runs.
    pub manifest_error: Option<String>,
}

impl ScriptEntry {
    /// Display name: the manifest's `name` when present, else the
    /// file stem.
    pub fn display_name(&self) -> &str {
        match &self.manifest {
            Some(m) => &m.name,
            None => &self.name,
        }
    }

    /// Manifest version, if a manifest is present.
    pub fn version(&self) -> Option<&str> {
        self.manifest.as_ref().map(|m| m.version.as_str())
    }

    /// Whether this script may run: no manifest error, and the
    /// manifest (if any) validates and declares kind `script` with the
    /// source matching this script's language.
    pub fn is_compatible(&self) -> bool {
        self.incompatibility_reason().is_none()
    }

    /// The reason this script may not run, or `None` if it may.
    pub fn incompatibility_reason(&self) -> Option<String> {
        if let Some(err) = &self.manifest_error {
            return Some(err.clone());
        }
        let Some(m) = &self.manifest else {
            return None;
        };
        if m.kind != ModKind::Script {
            return Some(format!("manifest kind is {:?}, expected script", m.kind));
        }
        let expected = self.language.expected_source();
        if m.source != expected {
            return Some(format!(
                "manifest source is {:?}, expected {:?} for a .{} script",
                m.source,
                expected,
                self.language.extension()
            ));
        }
        m.validate().err()
    }
}

/// Outcome of running (or skipping) one script in [`run_all`](ScriptLoader::run_all).
#[derive(Debug)]
pub enum ScriptOutcome {
    /// The script ran to completion.
    Ran,
    /// Listed but disabled — never run.
    SkippedDisabled,
    /// Listed but incompatible — never run; carries the reason.
    SkippedIncompatible(String),
    /// Ran and failed; carries the error.
    Failed(ScriptError),
}

impl ScriptOutcome {
    pub fn ran_successfully(&self) -> bool {
        matches!(self, ScriptOutcome::Ran)
    }
    pub fn was_skipped(&self) -> bool {
        matches!(
            self,
            ScriptOutcome::SkippedDisabled | ScriptOutcome::SkippedIncompatible(_)
        )
    }
}

/// Per-script result of [`run_all`](ScriptLoader::run_all).
/// One script failing never stops the others.
#[derive(Debug)]
pub struct ScriptRunResult {
    pub name: String,
    pub path: PathBuf,
    pub outcome: ScriptOutcome,
}

impl ScriptRunResult {
    pub fn ran_successfully(&self) -> bool {
        self.outcome.ran_successfully()
    }
}

/// What changed in the scripts folder since the last scan
/// (see [`refresh`](ScriptLoader::refresh)). Paths are relative to
/// the scripts folder.
#[derive(Debug, Clone, Default)]
pub struct ScriptChanges {
    pub added: Vec<PathBuf>,
    pub removed: Vec<PathBuf>,
    pub modified: Vec<PathBuf>,
}

impl ScriptChanges {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.modified.is_empty()
    }
}

/// Scans a `scripts/` folder and runs what it finds through a
/// [`ScriptEngine`]. Owns the entry list; the editor re-reads it
/// after [`discover`](Self::discover) / [`refresh`](Self::refresh).
pub struct ScriptLoader {
    dir: PathBuf,
    entries: Vec<ScriptEntry>,
    snapshot: HashMap<PathBuf, (SystemTime, u64)>,
    overrides: HashMap<PathBuf, bool>,
    /// Last-run bytes per script (relative path), for hot-reload:
    /// [`reload_changed`](Self::reload_changed) re-runs only scripts
    /// whose bytes differ from what last ran.
    last_content: HashMap<PathBuf, Vec<u8>>,
}

impl ScriptLoader {
    /// Create a loader for a scripts folder. Nothing is scanned yet;
    /// call [`discover`](Self::discover) first.
    pub fn new(dir: impl AsRef<Path>) -> Self {
        Self {
            dir: dir.as_ref().to_path_buf(),
            entries: Vec::new(),
            snapshot: HashMap::new(),
            overrides: HashMap::new(),
            last_content: HashMap::new(),
        }
    }

    /// The scripts folder this loader scans.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Current entries (empty until [`discover`](Self::discover)).
    pub fn entries(&self) -> &[ScriptEntry] {
        &self.entries
    }

    /// (Re)scan the folder recursively for `.lua` / `.sb` files.
    /// Entries are sorted alphabetically by relative path — that is
    /// the load order. A missing folder is not an error: it just
    /// means no scripts yet (a fresh project has no `scripts/`).
    pub fn discover(&mut self) -> Result<&[ScriptEntry], ScriptError> {
        let mut found: Vec<(PathBuf, PathBuf, ScriptLanguage)> = Vec::new();
        if self.dir.is_dir() {
            let mut visited = HashSet::new();
            collect_scripts(&self.dir, &self.dir, &mut found, &mut visited);
        }
        found.sort_by(|a, b| a.0.cmp(&b.0));

        let mut entries = Vec::with_capacity(found.len());
        let mut snapshot = HashMap::new();
        for (relative, path, language) in found {
            if let Ok(meta) = std::fs::metadata(&path) {
                if let Ok(mtime) = meta.modified() {
                    snapshot.insert(relative.clone(), (mtime, meta.len()));
                }
            }
            entries.push(self.make_entry(relative, path, language));
        }
        self.snapshot = snapshot;
        self.entries = entries;
        Ok(&self.entries)
    }

    fn make_entry(
        &self,
        relative: PathBuf,
        path: PathBuf,
        language: ScriptLanguage,
    ) -> ScriptEntry {
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let manifest_path = path.with_file_name(format!("{}{}", name, MANIFEST_SUFFIX));
        let mut manifest = None;
        let mut manifest_error = None;
        let mut enabled = true;
        if manifest_path.is_file() {
            match std::fs::read_to_string(&manifest_path) {
                Ok(text) => match serde_json::from_str::<ModManifest>(&text) {
                    Ok(m) => {
                        enabled = m.enabled;
                        manifest = Some(m);
                    }
                    Err(e) => {
                        manifest_error = Some(format!(
                            "invalid manifest {}: {}",
                            manifest_path.display(),
                            e
                        ));
                    }
                },
                Err(e) => {
                    manifest_error = Some(format!(
                        "cannot read manifest {}: {}",
                        manifest_path.display(),
                        e
                    ));
                }
            }
        }
        if let Some(ov) = self.overrides.get(&relative) {
            enabled = *ov;
        }
        ScriptEntry {
            name,
            path,
            relative_path: relative,
            language,
            enabled,
            manifest,
            manifest_path: if manifest_path.is_file() {
                Some(manifest_path)
            } else {
                None
            },
            manifest_error,
        }
    }

    /// Enable or disable a script by file stem or by relative path
    /// (e.g. `"hero"` or `"levels/intro.lua"`). Returns false when
    /// no entry matches. The override lives in memory; persist it
    /// by writing `"enabled": false` into the script's manifest.
    pub fn set_enabled(&mut self, name_or_path: &str, enabled: bool) -> bool {
        let mut matched = false;
        for entry in self.entries.iter_mut() {
            let rel = entry.relative_path.to_string_lossy();
            if entry.name == name_or_path || rel == name_or_path {
                entry.enabled = enabled;
                self.overrides.insert(entry.relative_path.clone(), enabled);
                matched = true;
            }
        }
        matched
    }

    /// Run one entry through the engine. Disabled scripts and
    /// incompatible / bad-manifest scripts fail cleanly with
    /// [`ScriptError`] and never execute. Lua runs as-is; Basic is
    /// transpiled to Lua first; Wasm is instantiated in the
    /// sandboxed WASI runtime — same engine, same globals, same
    /// scene in all three cases.
    pub fn run(&self, engine: &ScriptEngine, entry: &ScriptEntry) -> Result<(), ScriptError> {
        if !entry.enabled {
            return Err(ScriptError::ScriptDisabled(
                entry.display_name().to_string(),
            ));
        }
        if let Some(reason) = entry.incompatibility_reason() {
            return Err(ScriptError::Incompatible {
                name: entry.display_name().to_string(),
                reason,
            });
        }
        match entry.language {
            ScriptLanguage::Wasm => {
                let bytes = std::fs::read(&entry.path).map_err(|e| ScriptError::Io {
                    path: entry.path.display().to_string(),
                    source: e,
                })?;
                engine.load_wasm(&entry.name, &bytes)
            }
            ScriptLanguage::Lua | ScriptLanguage::Basic => {
                let source = std::fs::read_to_string(&entry.path).map_err(|e| ScriptError::Io {
                    path: entry.path.display().to_string(),
                    source: e,
                })?;
                match entry.language {
                    ScriptLanguage::Lua => engine.load_source(&source),
                    ScriptLanguage::Basic => {
                        let lua = transpile(&source)?;
                        engine.load_source(&lua)
                    }
                    ScriptLanguage::Wasm => unreachable!(),
                }
            }
        }
    }

    /// Run every entry in load order. Disabled / incompatible
    /// scripts are recorded as skipped, failures are recorded, and
    /// one script failing never stops the rest. Successfully run
    /// scripts are remembered (see [`reload_changed`](Self::reload_changed)).
    pub fn run_all(&mut self, engine: &ScriptEngine) -> Vec<ScriptRunResult> {
        let mut results = Vec::with_capacity(self.entries.len());
        for entry in self.entries.clone() {
            let outcome = if !entry.enabled {
                ScriptOutcome::SkippedDisabled
            } else if let Some(reason) = entry.incompatibility_reason() {
                ScriptOutcome::SkippedIncompatible(reason)
            } else {
                match self.run(engine, &entry) {
                    Ok(()) => {
                        if let Ok(bytes) = std::fs::read(&entry.path) {
                            self.last_content.insert(entry.relative_path.clone(), bytes);
                        }
                        ScriptOutcome::Ran
                    }
                    Err(e) => ScriptOutcome::Failed(e),
                }
            };
            results.push(ScriptRunResult {
                name: entry.display_name().to_string(),
                path: entry.path.clone(),
                outcome,
            });
        }
        results
    }

    /// Hot-reload one script by file stem or relative path: re-read
    /// it from disk and run it again in the same engine (same Lua
    /// state / same Wasm scene, so top-level code re-executes and
    /// functions / plugins are redefined). Returns the run result,
    /// or an error when no entry matches. See the hot-reload notes
    /// in the crate README: re-running a script is a re-execution,
    /// not an undo — scripts should be written idempotently.
    pub fn reload_script(
        &mut self,
        engine: &ScriptEngine,
        name_or_path: &str,
    ) -> Result<ScriptRunResult, ScriptError> {
        let entry = self
            .entries
            .iter()
            .find(|e| e.name == name_or_path || e.relative_path.to_string_lossy() == name_or_path)
            .cloned()
            .ok_or_else(|| ScriptError::Io {
                path: name_or_path.to_string(),
                source: std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "no such script in this loader",
                ),
            })?;
        let outcome = match self.run(engine, &entry) {
            Ok(()) => {
                if let Ok(bytes) = std::fs::read(&entry.path) {
                    self.last_content.insert(entry.relative_path.clone(), bytes);
                }
                ScriptOutcome::Ran
            }
            Err(e) => ScriptOutcome::Failed(e),
        };
        Ok(ScriptRunResult {
            name: entry.display_name().to_string(),
            path: entry.path.clone(),
            outcome,
        })
    }

    /// Hot-reload everything that changed on disk since it last ran:
    /// re-scans the folder, then re-runs added scripts and scripts
    /// whose bytes differ from their last run. Unchanged scripts are
    /// left alone; removed scripts are reported by
    /// [`refresh`](Self::refresh) but have no unload hook in v0.1
    /// (their Lua definitions stay in the engine state). Only
    /// changed scripts appear in the returned results.
    pub fn reload_changed(&mut self, engine: &ScriptEngine) -> Vec<ScriptRunResult> {
        // Re-scan first so new files are entries; ignore scan errors
        // here — a missing folder just means nothing to reload.
        let _ = self.discover();
        let mut results = Vec::new();
        for entry in self.entries.clone() {
            if !entry.enabled || entry.incompatibility_reason().is_some() {
                continue;
            }
            let Ok(bytes) = std::fs::read(&entry.path) else {
                continue;
            };
            if self.last_content.get(&entry.relative_path) == Some(&bytes) {
                continue; // unchanged since its last run
            }
            let outcome = match self.run(engine, &entry) {
                Ok(()) => {
                    self.last_content.insert(entry.relative_path.clone(), bytes);
                    ScriptOutcome::Ran
                }
                Err(e) => ScriptOutcome::Failed(e),
            };
            results.push(ScriptRunResult {
                name: entry.display_name().to_string(),
                path: entry.path.clone(),
                outcome,
            });
        }
        results
    }

    /// Re-scan and report what changed since the last
    /// [`discover`](Self::discover) / `refresh`. Polling-based live
    /// detection for v0.1: the editor calls this on a timer or on
    /// focus. The entry list is updated as a side effect.
    pub fn refresh(&mut self) -> Result<ScriptChanges, ScriptError> {
        let old = std::mem::take(&mut self.snapshot);
        self.discover()?;
        let new = &self.snapshot;
        let mut changes = ScriptChanges::default();
        for (path, stamp) in new {
            match old.get(path) {
                None => changes.added.push(path.clone()),
                Some(prev) if prev != stamp => changes.modified.push(path.clone()),
                _ => {}
            }
        }
        for path in old.keys() {
            if !new.contains_key(path) {
                changes.removed.push(path.clone());
            }
        }
        changes.added.sort();
        changes.removed.sort();
        changes.modified.sort();
        Ok(changes)
    }
}

/// Recursively collect (relative path, absolute path, language) for
/// `.lua` / `.sb` files under `dir`. Other files are ignored.
fn collect_scripts(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(PathBuf, PathBuf, ScriptLanguage)>,
    visited: &mut HashSet<PathBuf>,
) {
    let Ok(canonical_dir) = std::fs::canonicalize(dir) else {
        return;
    };
    if !visited.insert(canonical_dir) {
        return;
    }
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for item in read.flatten() {
        let path = item.path();
        if path.is_dir() {
            collect_scripts(root, &path, out, visited);
        } else if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            if let Some(lang) = ScriptLanguage::from_extension(ext) {
                let relative = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
                out.push((relative, path, lang));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn test_dir(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "sb-loader-test-{}-{}-{}",
            std::process::id(),
            n,
            tag
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(dir: &Path, rel: &str, content: &str) -> PathBuf {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(content.as_bytes()).unwrap();
        path
    }

    fn manifest(
        name: &str,
        version: &str,
        engine_version: &str,
        source: &str,
        enabled: bool,
    ) -> String {
        format!(
            r#"{{"name": "{}", "version": "{}", "engine_version": "{}", "kind": "script", "source": "{}", "enabled": {}}}"#,
            name, version, engine_version, source, enabled
        )
    }

    #[test]
    fn discover_lists_lua_and_basic_sorted_recursive() {
        let dir = test_dir("discover");
        write(&dir, "b.lua", "print('b')");
        write(&dir, "a.sb", "PRINT \"a\"");
        write(&dir, "levels/intro.lua", "print('intro')");
        write(&dir, "notes.txt", "ignored");
        write(&dir, "old.bas", "ignored: .bas is not the Basic extension");
        write(&dir, "code.rs", "ignored");

        let mut loader = ScriptLoader::new(&dir);
        let entries = loader.discover().unwrap().to_vec();
        assert_eq!(entries.len(), 3, "only .lua and .sb files are listed");
        let rels: Vec<String> = entries
            .iter()
            .map(|e| e.relative_path.to_string_lossy().to_string())
            .collect();
        assert_eq!(rels, vec!["a.sb", "b.lua", "levels/intro.lua"]);
        assert_eq!(entries[0].language, ScriptLanguage::Basic);
        assert_eq!(entries[0].name, "a");
        assert_eq!(entries[1].language, ScriptLanguage::Lua);
        assert!(entries.iter().all(|e| e.enabled));
        assert!(entries.iter().all(|e| e.is_compatible()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn discover_missing_folder_is_empty_not_an_error() {
        let dir = test_dir("missing").join("no-such-folder");
        let mut loader = ScriptLoader::new(&dir);
        let entries = loader.discover().unwrap();
        assert!(entries.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn discover_does_not_recurse_through_directory_symlink_cycle() {
        use std::os::unix::fs::symlink;

        let dir = test_dir("symlink-cycle");
        write(&dir, "real.lua", "print('real')");
        symlink(&dir, dir.join("cycle")).unwrap();

        let mut loader = ScriptLoader::new(&dir);
        let entries = loader.discover().unwrap();
        assert_eq!(entries.len(), 1, "the real script is found only once");
        assert_eq!(entries[0].relative_path, PathBuf::from("real.lua"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn basic_script_runs_through_transpiler_and_engine() {
        let dir = test_dir("basic-run");
        write(
            &dir,
            "hero.sb",
            "LET hero = CREATE SPRITE \"hero\"\nMOVE hero, 10, 20\nPRINT \"Hero ready\"",
        );
        let mut loader = ScriptLoader::new(&dir);
        loader.discover().unwrap();
        let engine = ScriptEngine::new().unwrap();
        let results = loader.run_all(&engine);
        assert_eq!(results.len(), 1);
        assert!(results[0].ran_successfully(), "{:?}", results[0].outcome);
        let scene = engine.scene();
        assert_eq!(scene.objects.len(), 1);
        assert_eq!(scene.objects[0].name, "hero");
        assert_eq!(scene.objects[0].position.x, 10.0);
        assert_eq!(scene.objects[0].position.y, 20.0);
        assert_eq!(engine.logs(), vec!["Hero ready"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lua_script_runs_through_the_same_engine() {
        let dir = test_dir("lua-run");
        write(
            &dir,
            "setup.lua",
            "local c = create_object(\"coin\", \"sprite\", 2, 1, 0)\nprint(\"coin:\", c)",
        );
        let mut loader = ScriptLoader::new(&dir);
        loader.discover().unwrap();
        let engine = ScriptEngine::new().unwrap();
        let results = loader.run_all(&engine);
        assert!(results[0].ran_successfully(), "{:?}", results[0].outcome);
        assert_eq!(engine.scene().objects.len(), 1);
        assert_eq!(engine.logs(), vec!["coin:\tobj-1"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disabled_script_is_listed_but_never_run() {
        let dir = test_dir("disabled");
        write(
            &dir,
            "off.lua",
            "create_object(\"ghost\", \"sprite\", 0, 0, 0)",
        );
        write(
            &dir,
            "off.manifest.json",
            &manifest("Off Script", "1.0.0", "0.1.0", "lua", false),
        );
        let mut loader = ScriptLoader::new(&dir);
        let entries = loader.discover().unwrap().to_vec();
        assert_eq!(entries.len(), 1);
        assert!(!entries[0].enabled, "manifest enabled:false disables");
        assert_eq!(entries[0].display_name(), "Off Script");
        assert_eq!(entries[0].version(), Some("1.0.0"));

        let engine = ScriptEngine::new().unwrap();
        let results = loader.run_all(&engine);
        assert!(matches!(results[0].outcome, ScriptOutcome::SkippedDisabled));
        assert!(
            engine.scene().objects.is_empty(),
            "disabled script never ran"
        );

        // Re-enable at runtime and it runs.
        assert!(loader.set_enabled("off", true));
        let results = loader.run_all(&engine);
        assert!(results[0].ran_successfully(), "{:?}", results[0].outcome);
        assert_eq!(engine.scene().objects.len(), 1);
        assert!(!loader.set_enabled("no-such-script", true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn incompatible_engine_version_fails_cleanly() {
        let dir = test_dir("incompatible");
        write(
            &dir,
            "future.lua",
            "create_object(\"x\", \"sprite\", 0, 0, 0)",
        );
        write(
            &dir,
            "future.manifest.json",
            &manifest("Future Script", "2.0.0", "0.2.0", "lua", true),
        );
        let mut loader = ScriptLoader::new(&dir);
        let entries = loader.discover().unwrap().to_vec();
        assert_eq!(entries.len(), 1);
        assert!(!entries[0].is_compatible());
        let reason = entries[0].incompatibility_reason().unwrap();
        assert!(
            reason.contains("0.2.0"),
            "reason names the version: {reason}"
        );

        let engine = ScriptEngine::new().unwrap();
        let results = loader.run_all(&engine);
        assert!(
            matches!(results[0].outcome, ScriptOutcome::SkippedIncompatible(_)),
            "{:?}",
            results[0].outcome
        );
        assert!(
            engine.scene().objects.is_empty(),
            "incompatible script never ran"
        );

        // Direct run() fails with a clean Incompatible error.
        let err = loader.run(&engine, &entries[0]).unwrap_err();
        assert!(
            matches!(err, ScriptError::Incompatible { .. }),
            "got: {err}"
        );
        assert!(err.to_string().contains("0.2.0"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn malformed_manifest_fails_cleanly() {
        let dir = test_dir("bad-manifest");
        write(&dir, "broken.lua", "print('should not run')");
        write(&dir, "broken.manifest.json", "{ this is not json");
        let mut loader = ScriptLoader::new(&dir);
        let entries = loader.discover().unwrap().to_vec();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].manifest_error.is_some());
        assert!(!entries[0].is_compatible());

        let engine = ScriptEngine::new().unwrap();
        let results = loader.run_all(&engine);
        assert!(
            matches!(results[0].outcome, ScriptOutcome::SkippedIncompatible(_)),
            "{:?}",
            results[0].outcome
        );
        assert!(
            engine.logs().is_empty(),
            "script with bad manifest never ran"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn manifest_name_and_version_are_respected() {
        let dir = test_dir("manifest-fields");
        write(&dir, "pack.sb", "PRINT \"pack\"");
        write(
            &dir,
            "pack.manifest.json",
            &manifest("Coin Pack Scripts", "1.2.3", "0.1.0", "basic", true),
        );
        let mut loader = ScriptLoader::new(&dir);
        let entries = loader.discover().unwrap().to_vec();
        assert_eq!(entries[0].display_name(), "Coin Pack Scripts");
        assert_eq!(entries[0].version(), Some("1.2.3"));
        assert!(entries[0].is_compatible());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_all_continues_after_a_failing_script() {
        let dir = test_dir("continue-after-fail");
        write(&dir, "a_broken.lua", "this is not valid lua !!!");
        write(
            &dir,
            "b_good.lua",
            "create_object(\"ok\", \"sprite\", 0, 0, 0)",
        );
        let mut loader = ScriptLoader::new(&dir);
        loader.discover().unwrap();
        let engine = ScriptEngine::new().unwrap();
        let results = loader.run_all(&engine);
        assert_eq!(results.len(), 2);
        assert!(
            matches!(results[0].outcome, ScriptOutcome::Failed(_)),
            "broken script fails: {:?}",
            results[0].outcome
        );
        assert!(results[1].ran_successfully(), "good script still ran");
        assert_eq!(engine.scene().objects.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refresh_detects_added_removed_and_modified() {
        let dir = test_dir("refresh");
        write(&dir, "a.lua", "print('a')");
        let mut loader = ScriptLoader::new(&dir);
        loader.discover().unwrap();

        // No change -> empty diff.
        let changes = loader.refresh().unwrap();
        assert!(changes.is_empty());

        // Add + modify (sleep so the mtime actually moves on coarse filesystems).
        write(&dir, "b.lua", "print('b')");
        std::thread::sleep(std::time::Duration::from_millis(1100));
        write(&dir, "a.lua", "print('a2')");
        let changes = loader.refresh().unwrap();
        assert_eq!(changes.added, vec![PathBuf::from("b.lua")]);
        assert_eq!(changes.modified, vec![PathBuf::from("a.lua")]);
        assert!(changes.removed.is_empty());

        // Remove.
        std::fs::remove_file(dir.join("b.lua")).unwrap();
        let changes = loader.refresh().unwrap();
        assert_eq!(changes.removed, vec![PathBuf::from("b.lua")]);
        assert!(!changes.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn checked_in_demo_scripts_run() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scripts");
        let mut loader = ScriptLoader::new(&dir);
        let entries = loader.discover().unwrap().to_vec();
        assert_eq!(
            entries.len(),
            3,
            "demo folder has counter.sb + demo.wasm + hello.lua"
        );
        assert_eq!(
            entries[0].relative_path.to_string_lossy(),
            "counter.sb",
            "alphabetical load order: counter.sb first"
        );
        assert_eq!(
            entries[1].relative_path.to_string_lossy(),
            "demo.wasm",
            "demo.wasm second"
        );
        assert_eq!(entries[0].display_name(), "Counter Demo");
        assert_eq!(entries[1].display_name(), "Demo Wasm");
        let engine = ScriptEngine::new().unwrap();
        let results = loader.run_all(&engine);
        assert!(
            results.iter().all(|r| r.ran_successfully()),
            "{:?}",
            results
        );
        assert_eq!(engine.scene().objects.len(), 3);
        assert!(engine.scene().objects.iter().any(|o| o.name == "wasm-demo"));
        assert!(engine.logs().iter().any(|l| l.contains("hello.lua")));
        assert!(engine.logs().iter().any(|l| l.contains("demo.wasm")));
        assert_eq!(
            engine
                .logs()
                .iter()
                .filter(|l| l.contains("counter.sb"))
                .count(),
            3
        );
    }

    // --- Hot reload ---

    #[test]
    fn reload_changed_reruns_only_modified_lua() {
        let dir = test_dir("hotreload-lua");
        // The script moves an object the engine already owns.
        write(
            &dir,
            "mover.lua",
            "move_object(\"obj-1\", 1, 0, 0)\nprint(\"mover v1\")",
        );
        let mut loader = ScriptLoader::new(&dir);
        loader.discover().unwrap();
        let engine = ScriptEngine::new().unwrap();
        engine
            .load_source("create_object(\"hero\", \"sprite\", 0, 0, 0)")
            .unwrap();
        let results = loader.run_all(&engine);
        assert_eq!(results.len(), 1);
        assert!(results[0].ran_successfully());
        assert_eq!(engine.scene().objects[0].position.x, 1.0);
        assert_eq!(engine.logs(), vec!["mover v1"]);

        // No change -> nothing to reload.
        assert!(loader.reload_changed(&engine).is_empty());

        // Modify the file: new position + new print.
        write(
            &dir,
            "mover.lua",
            "move_object(\"obj-1\", 5, 0, 0)\nprint(\"mover v2\")",
        );
        let results = loader.reload_changed(&engine);
        assert_eq!(results.len(), 1, "only the modified script re-ran");
        assert!(results[0].ran_successfully(), "{:?}", results[0].outcome);
        assert_eq!(engine.scene().objects[0].position.x, 5.0);
        assert_eq!(engine.logs(), vec!["mover v1", "mover v2"]);

        // And again with no further change: nothing.
        assert!(loader.reload_changed(&engine).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reload_changed_reruns_modified_basic() {
        let dir = test_dir("hotreload-basic");
        write(&dir, "greeter.sb", "PRINT \"hello v1\"");
        let mut loader = ScriptLoader::new(&dir);
        loader.discover().unwrap();
        let engine = ScriptEngine::new().unwrap();
        loader.run_all(&engine);
        assert_eq!(engine.logs(), vec!["hello v1"]);

        write(&dir, "greeter.sb", "PRINT \"hello v2\"");
        let results = loader.reload_changed(&engine);
        assert_eq!(results.len(), 1);
        assert!(results[0].ran_successfully());
        assert_eq!(engine.logs(), vec!["hello v1", "hello v2"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reload_changed_picks_up_added_scripts_only() {
        let dir = test_dir("hotreload-added");
        write(&dir, "a.lua", "print(\"a\")");
        let mut loader = ScriptLoader::new(&dir);
        loader.discover().unwrap();
        let engine = ScriptEngine::new().unwrap();
        loader.run_all(&engine);
        assert_eq!(engine.logs(), vec!["a"]);

        write(&dir, "b.lua", "print(\"b\")");
        let results = loader.reload_changed(&engine);
        assert_eq!(results.len(), 1, "only the new script ran");
        assert_eq!(results[0].name, "b");
        assert!(results[0].ran_successfully());
        assert_eq!(engine.logs(), vec!["a", "b"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reload_script_explicit_by_name() {
        let dir = test_dir("hotreload-explicit");
        write(&dir, "mover.lua", "print(\"one\")");
        let mut loader = ScriptLoader::new(&dir);
        loader.discover().unwrap();
        let engine = ScriptEngine::new().unwrap();
        loader.run_all(&engine);

        write(&dir, "mover.lua", "print(\"two\")");
        let result = loader.reload_script(&engine, "mover").unwrap();
        assert!(result.ran_successfully(), "{:?}", result.outcome);
        assert_eq!(engine.logs(), vec!["one", "two"]);

        assert!(loader.reload_script(&engine, "no-such-script").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reload_changed_skips_disabled_and_incompatible() {
        let dir = test_dir("hotreload-skip");
        write(&dir, "off.lua", "print(\"off\")");
        write(
            &dir,
            "off.manifest.json",
            &manifest("Off Script", "1.0.0", "0.1.0", "lua", false),
        );
        let mut loader = ScriptLoader::new(&dir);
        loader.discover().unwrap();
        let engine = ScriptEngine::new().unwrap();
        loader.run_all(&engine);
        assert!(engine.logs().is_empty());

        // Modify the disabled script: reload must still skip it.
        write(&dir, "off.lua", "print(\"off v2\")");
        assert!(loader.reload_changed(&engine).is_empty());
        assert!(engine.logs().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // --- Wasm via the loader ---

    #[test]
    fn wasm_plugin_discovers_and_runs_via_loader() {
        let dir = test_dir("wasm-loader");
        let wat = r#"
(module
  (import "env" "create_object" (func $create_object (param i32 i32 i32 i32 f64 f64 f64) (result i32)))
  (import "env" "log" (func $log (param i32 i32)))
  (memory (export "memory") 1)
  (data (i32.const 0) "wasm-hero")
  (data (i32.const 16) "sprite")
  (data (i32.const 32) "wasm via loader")
  (func (export "on_start")
    (drop (call $create_object (i32.const 0) (i32.const 9) (i32.const 16) (i32.const 6)
      (f64.const 3) (f64.const 4) (f64.const 0)))
    (call $log (i32.const 32) (i32.const 15))
  )
)
"#;
        let bytes = wat::parse_str(wat).unwrap();
        let wasm_path = dir.join("demo.wasm");
        std::fs::write(&wasm_path, &bytes).unwrap();
        // Wasm manifests must declare the .wasm filename (library).
        write(
            &dir,
            "demo.manifest.json",
            r#"{"name": "Demo Wasm", "version": "1.0.0", "engine_version": "0.1.0", "kind": "script", "source": "wasm", "library": "demo.wasm"}"#,
        );
        let mut loader = ScriptLoader::new(&dir);
        let entries = loader.discover().unwrap().to_vec();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].language, ScriptLanguage::Wasm);
        assert_eq!(entries[0].display_name(), "Demo Wasm");
        assert!(entries[0].is_compatible());

        let engine = ScriptEngine::new().unwrap();
        let results = loader.run_all(&engine);
        assert!(results[0].ran_successfully(), "{:?}", results[0].outcome);
        assert_eq!(engine.scene().objects.len(), 1);
        assert_eq!(engine.scene().objects[0].name, "wasm-hero");
        assert_eq!(engine.logs(), vec!["wasm via loader"]);

        // Wrong manifest source for a .wasm file is incompatible.
        write(
            &dir,
            "demo.manifest.json",
            r#"{"name": "Demo Wasm", "version": "1.0.0", "engine_version": "0.1.0", "kind": "script", "source": "lua", "library": "demo.wasm"}"#,
        );
        loader.discover().unwrap();
        assert!(!loader.entries()[0].is_compatible());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
