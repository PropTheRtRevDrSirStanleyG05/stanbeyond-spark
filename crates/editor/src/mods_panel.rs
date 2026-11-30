//! Mods panel state for the editor (v0.1).
//!
//! Lists detected mods / addons / scripts with enable/disable
//! checkboxes. The panel reads from the same detection types the
//! engine uses ([`engine_core::mods`]): startup scan of `mods/`,
//! `addons/`, `scripts/` under each root (engine install + project),
//! merged into one [`engine_core::mods::ModRegistry`].
//!
//! What is listed (all with the same enable/disable checkbox):
//! * Manifest mods: a folder (or `<name>.manifest.json` file) with a
//!   `manifest.json` — JSON, native, WASM, Lua and Basic mods.
//! * Bare files with no manifest: `.lua` and `.basic` scripts,
//!   `.wasm` plugins (auto-detected, synthetic manifest).
//! * Mod packs: `.zip` / `.sbmod` single-file bundles, inspected via
//!   [`engine_core::mods::ModPack::inspect`] (manifest + contents
//!   validated, never blindly trusted). Installing a pack
//!   ([`ModsPanelState::install_pack_file`]) extracts it into
//!   `mods/<name>/` via [`engine_core::mods::install_pack`].
//! * JSON mod files (`.json` with a `manifest` + `objects`/`events`)
//!   are parsed as [`engine_core::mods::JsonMod`].
//!
//! Native trust rule (binding): native DLL (Windows) / `.so` (Linux)
//! mods are trusted code and are NEVER auto-run. The panel forces
//! them to disabled on first detection, and enabling one returns
//! [`EnableOutcome::NeedsConfirmation`] with the trust warning — the
//! user must explicitly confirm. There is NO macOS target and no
//! `.dylib` anywhere. WASM / Lua / Basic / JSON mods are sandboxed
//! and need no confirmation.
//!
//! No node graph for mods, ever: JSON mods are edited as data
//! (dropdowns/checkboxes), never as graphs.
//!
//! Live watching (v0.1): there is no OS-notify watcher wired in yet.
//! [`ModWatcher`] is a polling watcher — `poll()` re-runs the
//! startup scan, so dropping a file in and polling lists it with no
//! restart. A `notify`-based live watcher is a later phase.

use engine_core::mods::{
    install_pack, JsonMod, ModEntry, ModManifest, ModPack, ModRegistry, ModSource, ENGINE_VERSION,
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Folders scanned under each root, in order.
pub const MOD_FOLDERS: &[&str] = &["mods", "addons", "scripts"];

/// Trust warning shown before a native mod can be enabled.
/// The user must explicitly confirm after reading this.
pub const NATIVE_TRUST_WARNING: &str =
    "TRUSTED CODE WARNING: this is a native mod (Windows .DLL / Linux .so). \
Native mods run as full native code inside the engine process with the same \
permissions as the engine itself — they can read/write files, access the \
network, and run arbitrary code. Only enable native mods you obtained from a \
source you trust. Sandboxed mods (JSON, WASM, Lua, Basic) do not need this \
warning. This mod will NOT run until you explicitly confirm.";

fn trust_warning_for(entry: &ModEntry) -> String {
    format!(
        "{NATIVE_TRUST_WARNING}\n\nMod: {} (v{})\nLibrary: {}\nEntry point: {}\nPermissions requested: {}",
        entry.manifest.name,
        entry.manifest.version,
        entry.manifest.library.as_deref().unwrap_or("(none)"),
        entry.manifest.entry_point.as_deref().unwrap_or("(none)"),
        if entry.manifest.permissions.is_empty() {
            "(none)".to_string()
        } else {
            entry.manifest.permissions.join(", ")
        }
    )
}

/// Result of asking to enable/disable a mod.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnableOutcome {
    /// The toggle was applied.
    Applied,
    /// A native mod: the toggle was NOT applied. The caller must show
    /// `warning` to the user and call `confirm_enable_native` only
    /// after explicit confirmation.
    NeedsConfirmation { warning: String },
}

/// The whole state of the Mods panel.
#[derive(Debug, Default)]
pub struct ModsPanelState {
    /// Detected mods, the single source of truth for enable/disable.
    pub registry: ModRegistry,
    /// Roots scanned (engine install first, then project).
    pub roots: Vec<PathBuf>,
    /// Non-fatal problems found during the last scan (bad manifests,
    /// unreadable packs, bare native libraries, ...). Entries with
    /// problems are NOT listed.
    pub scan_errors: Vec<String>,
    /// Names of entries that are packs (`.zip` / `.sbmod` files not
    /// yet installed as folders).
    pub pack_names: HashSet<String>,
    /// Name of a native mod awaiting explicit user confirmation.
    pub pending_native_confirm: Option<String>,
}

impl ModsPanelState {
    pub fn new(roots: Vec<PathBuf>) -> Self {
        let mut state = Self {
            registry: ModRegistry::new(),
            roots,
            scan_errors: Vec::new(),
            pack_names: HashSet::new(),
            pending_native_confirm: None,
        };
        state.rescan();
        state
    }

    /// Re-run the startup scan over all roots. Preserves the
    /// enable/disable toggles the user already set in this session
    /// (by mod name); newly detected native mods start disabled
    /// (never auto-run — see module docs).
    pub fn rescan(&mut self) {
        let preserved: Vec<(String, bool, bool)> = self
            .registry
            .entries
            .iter()
            .map(|e| {
                (
                    e.manifest.name.clone(),
                    e.manifest.enabled,
                    e.manifest.requires_opt_in(),
                )
            })
            .collect();
        self.registry = ModRegistry::new();
        self.scan_errors.clear();
        self.pack_names.clear();
        for root in self.roots.clone() {
            self.scan_root(&root);
        }
        for (name, enabled, was_native) in preserved {
            if enabled
                && !was_native
                && self
                    .registry
                    .entries
                    .iter()
                    .any(|entry| entry.manifest.name == name && entry.manifest.requires_opt_in())
            {
                continue;
            }
            self.registry.set_enabled(&name, enabled);
        }
    }

    /// The trust warning for a native mod, if `name` is one.
    pub fn warning_for(&self, name: &str) -> Option<String> {
        self.registry
            .entries
            .iter()
            .find(|e| e.manifest.name == name)
            .filter(|e| e.manifest.requires_opt_in())
            .map(trust_warning_for)
    }

    /// Request to set a mod's enabled checkbox.
    ///
    /// * Native mod + enabling + `confirmed == false` → returns
    ///   [`EnableOutcome::NeedsConfirmation`] and changes nothing.
    /// * Everything else → applies immediately.
    pub fn set_enabled(
        &mut self,
        name: &str,
        enabled: bool,
        confirmed: bool,
    ) -> Result<EnableOutcome, String> {
        let entry = self
            .registry
            .entries
            .iter()
            .find(|e| e.manifest.name == name)
            .ok_or_else(|| format!("no mod named '{name}'"))?;
        if enabled && entry.manifest.requires_opt_in() && !confirmed {
            self.pending_native_confirm = Some(name.to_string());
            return Ok(EnableOutcome::NeedsConfirmation {
                warning: trust_warning_for(entry),
            });
        }
        self.registry.set_enabled(name, enabled);
        if !enabled && self.pending_native_confirm.as_deref() == Some(name) {
            self.pending_native_confirm = None;
        }
        Ok(EnableOutcome::Applied)
    }

    /// Enable a native mod after the user explicitly confirmed the
    /// trust warning. Returns false if the mod does not exist or is
    /// not native.
    pub fn confirm_enable_native(&mut self, name: &str) -> bool {
        let is_native = self
            .registry
            .entries
            .iter()
            .find(|e| e.manifest.name == name)
            .map(|e| e.manifest.requires_opt_in())
            .unwrap_or(false);
        if !is_native {
            return false;
        }
        self.registry.set_enabled(name, true);
        if self.pending_native_confirm.as_deref() == Some(name) {
            self.pending_native_confirm = None;
        }
        true
    }

    /// Install a `.zip` / `.sbmod` pack file into `mods_dir`, then
    /// rescan so the installed mod appears in the list.
    pub fn install_pack_file(
        &mut self,
        pack_path: &Path,
        mods_dir: &Path,
        overwrite: bool,
    ) -> Result<ModEntry, String> {
        let bytes = std::fs::read(pack_path)
            .map_err(|e| format!("cannot read pack {}: {}", pack_path.display(), e))?;
        let entry = install_pack(&bytes, mods_dir, overwrite)?;
        self.rescan();
        Ok(entry)
    }

    /// All listed entries, in scan order.
    pub fn entries(&self) -> &[ModEntry] {
        &self.registry.entries
    }

    /// True if the named entry is a pack file (not yet installed).
    pub fn is_pack(&self, name: &str) -> bool {
        self.pack_names.contains(name)
    }

    fn scan_root(&mut self, root: &Path) {
        for folder in MOD_FOLDERS {
            let dir = root.join(folder);
            if !dir.is_dir() {
                continue;
            }
            let read = match std::fs::read_dir(&dir) {
                Ok(r) => r,
                Err(e) => {
                    self.scan_errors
                        .push(format!("cannot read {}: {}", dir.display(), e));
                    continue;
                }
            };
            for item in read.flatten() {
                let path = item.path();
                let file_name = item.file_name().to_string_lossy().to_string();
                if path.is_dir() {
                    // Mod folder: look for manifest.json inside.
                    let manifest_path = path.join("manifest.json");
                    if manifest_path.is_file() {
                        self.add_manifest_file(&manifest_path, folder, &path);
                    }
                    continue;
                }
                if file_name == "manifest.json" || file_name.ends_with(".manifest.json") {
                    self.add_manifest_file(&path, folder, &path);
                } else if file_name.ends_with(".json") {
                    self.add_json_mod_file(&path, folder);
                } else if file_name.ends_with(".lua") {
                    self.add_bare_file(&path, folder, ModSource::Lua, "Lua script");
                } else if file_name.ends_with(".basic") {
                    self.add_bare_file(&path, folder, ModSource::Basic, "STANBEYOND Basic script");
                } else if file_name.ends_with(".wasm") {
                    self.add_bare_file(&path, folder, ModSource::Wasm, "WASM plugin");
                } else if file_name.ends_with(".zip") || file_name.ends_with(".sbmod") {
                    self.add_pack_file(&path, folder);
                } else if file_name.ends_with(".dll") || file_name.ends_with(".so") {
                    self.scan_errors.push(format!(
                        "native library {} has no manifest.json alongside it and was ignored \
                         (native mods need a manifest with entry_point + library)",
                        path.display()
                    ));
                }
                // Anything else in these folders is ignored silently.
            }
        }
    }

    fn add_entry(&mut self, mut entry: ModEntry) {
        // Native mods are NEVER auto-enabled on detection.
        if entry.manifest.requires_opt_in() {
            entry.manifest.enabled = false;
        }
        self.registry.add(entry);
    }

    fn add_manifest_file(&mut self, manifest_path: &Path, folder: &str, mod_path: &Path) {
        let text = match std::fs::read_to_string(manifest_path) {
            Ok(t) => t,
            Err(e) => {
                self.scan_errors
                    .push(format!("cannot read {}: {}", manifest_path.display(), e));
                return;
            }
        };
        let manifest: ModManifest = match serde_json::from_str(&text) {
            Ok(m) => m,
            Err(e) => {
                self.scan_errors.push(format!(
                    "invalid manifest {}: {}",
                    manifest_path.display(),
                    e
                ));
                return;
            }
        };
        if let Err(e) = manifest.validate() {
            self.scan_errors.push(format!(
                "manifest {} rejected: {}",
                manifest_path.display(),
                e
            ));
            return;
        }
        self.add_entry(ModEntry {
            manifest,
            folder: folder.to_string(),
            path: mod_path.to_string_lossy().to_string(),
        });
    }

    fn add_json_mod_file(&mut self, path: &Path, folder: &str) {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) => {
                self.scan_errors
                    .push(format!("cannot read {}: {}", path.display(), e));
                return;
            }
        };
        match JsonMod::from_json(&text) {
            Ok(m) => self.add_entry(ModEntry {
                manifest: m.manifest,
                folder: folder.to_string(),
                path: path.to_string_lossy().to_string(),
            }),
            Err(e) => self
                .scan_errors
                .push(format!("JSON mod {} rejected: {}", path.display(), e)),
        }
    }

    fn add_bare_file(&mut self, path: &Path, folder: &str, source: ModSource, label: &str) {
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "unnamed".to_string());
        let file_name = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let kind = match source {
            ModSource::Lua | ModSource::Basic => engine_core::mods::ModKind::Script,
            _ => engine_core::mods::ModKind::Mod,
        };
        let manifest = ModManifest {
            name: stem,
            version: "1.0.0".to_string(),
            engine_version: ENGINE_VERSION.to_string(),
            kind,
            source,
            entry_point: None,
            library: Some(file_name),
            permissions: vec![],
            description: format!("Auto-detected {label} (no manifest.json)"),
            enabled: true,
        };
        if let Err(e) = manifest.validate() {
            self.scan_errors
                .push(format!("auto-detected {} rejected: {}", path.display(), e));
            return;
        }
        self.add_entry(ModEntry {
            manifest,
            folder: folder.to_string(),
            path: path.to_string_lossy().to_string(),
        });
    }

    fn add_pack_file(&mut self, path: &Path, folder: &str) {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) => {
                self.scan_errors
                    .push(format!("cannot read pack {}: {}", path.display(), e));
                return;
            }
        };
        match ModPack::inspect(&bytes) {
            Ok(pack) => {
                self.pack_names.insert(pack.manifest.name.clone());
                self.add_entry(ModEntry {
                    manifest: pack.manifest,
                    folder: folder.to_string(),
                    path: path.to_string_lossy().to_string(),
                });
            }
            Err(e) => self
                .scan_errors
                .push(format!("pack {} rejected: {}", path.display(), e)),
        }
    }
}

/// Polling file watcher (v0.1 stub for OS-notify watching).
///
/// There is no `notify`-based live watcher wired in yet. `poll()`
/// re-runs the panel's startup scan, so dropping a file into
/// `mods/` / `addons/` / `scripts/` and polling lists it with no
/// restart — that is the v0.1 live behaviour. A `notify`-based
/// watcher that pushes changes is a later phase.
#[derive(Debug, Default)]
pub struct ModWatcher;

impl ModWatcher {
    pub fn new() -> Self {
        Self
    }

    /// Human-readable status of the watcher implementation.
    pub fn status(&self) -> &'static str {
        "polling (rescan on poll); notify-based live watcher not yet wired"
    }

    /// Re-scan the panel's roots. Returns the number of entries
    /// listed after the poll.
    pub fn poll(&mut self, panel: &mut ModsPanelState) -> usize {
        panel.rescan();
        panel.registry.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::mods::ModSource;
    use std::io::Write;

    fn tmp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("stanbeyond-mods-panel-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    fn json_manifest(name: &str) -> String {
        format!(
            r#"{{"name": "{name}", "version": "1.0.0", "engine_version": "0.1.0",
                "kind": "mod", "source": "json", "description": "test mod"}}"#
        )
    }

    fn native_manifest(name: &str) -> String {
        format!(
            r#"{{"name": "{name}", "version": "1.0.0", "engine_version": "0.1.0",
                "kind": "mod", "source": "native", "entry_point": "stanbeyond_register",
                "library": "cool.dll", "permissions": ["filesystem.read"]}}"#
        )
    }

    fn pack_bytes(manifest: &str) -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("manifest.json", options).unwrap();
            zip.write_all(manifest.as_bytes()).unwrap();
            zip.start_file("assets/coin.png", options).unwrap();
            zip.write_all(b"fake-png").unwrap();
            zip.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn scan_finds_manifest_mods_in_all_three_folders() {
        let root = tmp_root("scan-all");
        write(
            &root.join("mods/coin-pack/manifest.json"),
            &json_manifest("Coin Pack"),
        );
        write(
            &root.join("addons/cool-dll/manifest.json"),
            &native_manifest("Cool DLL"),
        );
        write(
            &root.join("scripts/helper/manifest.json"),
            &r#"{"name": "Helper", "version": "1.0.0", "engine_version": "0.1.0",
                "kind": "script", "source": "lua", "library": "helper.lua"}"#,
        );
        let panel = ModsPanelState::new(vec![root.clone()]);
        assert_eq!(panel.entries().len(), 3, "errors: {:?}", panel.scan_errors);
        assert!(panel
            .entries()
            .iter()
            .any(|e| e.manifest.name == "Coin Pack" && e.folder == "mods"));
        assert!(panel
            .entries()
            .iter()
            .any(|e| e.manifest.name == "Cool DLL" && e.folder == "addons"));
        assert!(panel
            .entries()
            .iter()
            .any(|e| e.manifest.name == "Helper" && e.folder == "scripts"));
        // JSON + Lua start enabled; native starts DISABLED (never auto-run).
        let coin = panel
            .entries()
            .iter()
            .find(|e| e.manifest.name == "Coin Pack")
            .unwrap();
        assert!(coin.manifest.enabled);
        let dll = panel
            .entries()
            .iter()
            .find(|e| e.manifest.name == "Cool DLL")
            .unwrap();
        assert!(!dll.manifest.enabled);
        assert!(panel.registry.enabled_native().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scan_detects_bare_lua_basic_wasm_files() {
        let root = tmp_root("scan-bare");
        write(&root.join("scripts/wander.lua"), "-- wander");
        write(&root.join("scripts/quest.basic"), "PRINT \"hi\"");
        write(&root.join("mods/physics.wasm"), "fake-wasm-bytes");
        let panel = ModsPanelState::new(vec![root.clone()]);
        assert_eq!(panel.entries().len(), 3, "errors: {:?}", panel.scan_errors);
        let by_name = |n: &str| {
            panel
                .entries()
                .iter()
                .find(|e| e.manifest.name == n)
                .unwrap()
        };
        assert_eq!(by_name("wander").manifest.source, ModSource::Lua);
        assert_eq!(by_name("quest").manifest.source, ModSource::Basic);
        assert_eq!(by_name("physics").manifest.source, ModSource::Wasm);
        assert!(by_name("physics").manifest.library.as_deref() == Some("physics.wasm"));
        assert!(panel.entries().iter().all(|e| e.manifest.enabled));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scan_detects_packs_and_rejects_bad_ones() {
        let root = tmp_root("scan-packs");
        let bytes = pack_bytes(&json_manifest("Pack Mod"));
        std::fs::create_dir_all(root.join("mods")).unwrap();
        std::fs::write(root.join("mods/pack.sbmod"), &bytes).unwrap();
        std::fs::write(root.join("mods/broken.zip"), b"not a zip at all").unwrap();
        let panel = ModsPanelState::new(vec![root.clone()]);
        assert_eq!(panel.entries().len(), 1, "errors: {:?}", panel.scan_errors);
        assert_eq!(panel.entries()[0].manifest.name, "Pack Mod");
        assert!(panel.is_pack("Pack Mod"));
        assert_eq!(panel.scan_errors.len(), 1);
        assert!(panel.scan_errors[0].contains("broken.zip"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn invalid_manifest_is_reported_not_listed() {
        let root = tmp_root("scan-invalid");
        write(
            &root.join("mods/old/manifest.json"),
            &r#"{"name": "Old", "version": "1.0.0", "engine_version": "0.2.0",
                "kind": "mod", "source": "json"}"#,
        );
        write(&root.join("mods/broken/manifest.json"), "{not json");
        let panel = ModsPanelState::new(vec![root.clone()]);
        assert!(panel.entries().is_empty());
        assert_eq!(panel.scan_errors.len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bare_native_library_without_manifest_is_ignored_with_error() {
        let root = tmp_root("scan-bare-dll");
        std::fs::create_dir_all(root.join("mods")).unwrap();
        std::fs::write(root.join("mods/lonely.dll"), b"MZ...").unwrap();
        std::fs::write(root.join("mods/lonely.so"), b"ELF...").unwrap();
        let panel = ModsPanelState::new(vec![root.clone()]);
        assert!(panel.entries().is_empty());
        assert_eq!(panel.scan_errors.len(), 2);
        assert!(panel.scan_errors.iter().all(|e| e.contains("no manifest")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn native_enable_requires_confirmation_then_applies() {
        let root = tmp_root("native-optin");
        write(
            &root.join("mods/cool/manifest.json"),
            &native_manifest("Cool DLL"),
        );
        let mut panel = ModsPanelState::new(vec![root.clone()]);
        // Unconfirmed enable: refused, still disabled, warning returned.
        let outcome = panel.set_enabled("Cool DLL", true, false).unwrap();
        match outcome {
            EnableOutcome::NeedsConfirmation { warning } => {
                assert!(warning.contains("TRUSTED CODE WARNING"));
                assert!(warning.contains("Cool DLL"));
                assert!(warning.contains("cool.dll"));
                assert!(warning.contains("stanbeyond_register"));
            }
            other => panic!("expected NeedsConfirmation, got {other:?}"),
        }
        assert_eq!(panel.pending_native_confirm.as_deref(), Some("Cool DLL"));
        assert!(panel.registry.enabled_native().is_empty());
        // Explicit confirmation enables it.
        assert!(panel.confirm_enable_native("Cool DLL"));
        assert_eq!(panel.registry.enabled_native().len(), 1);
        assert!(panel.pending_native_confirm.is_none());
        // Disabling needs no confirmation.
        assert_eq!(
            panel.set_enabled("Cool DLL", false, false).unwrap(),
            EnableOutcome::Applied
        );
        assert!(panel.registry.enabled_native().is_empty());
        // Unknown mod errors.
        assert!(panel.set_enabled("Nope", true, true).is_err());
        assert!(!panel.confirm_enable_native("Nope"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn json_mod_toggle_applies_directly() {
        let root = tmp_root("json-toggle");
        write(
            &root.join("mods/coin/manifest.json"),
            &json_manifest("Coin Pack"),
        );
        let mut panel = ModsPanelState::new(vec![root.clone()]);
        assert_eq!(
            panel.set_enabled("Coin Pack", false, false).unwrap(),
            EnableOutcome::Applied
        );
        assert!(panel.registry.enabled().is_empty());
        assert_eq!(
            panel.set_enabled("Coin Pack", true, false).unwrap(),
            EnableOutcome::Applied
        );
        assert_eq!(panel.registry.enabled().len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rescan_preserves_toggles_and_picks_up_new_files() {
        let root = tmp_root("rescan-preserve");
        write(
            &root.join("mods/coin/manifest.json"),
            &json_manifest("Coin Pack"),
        );
        let mut panel = ModsPanelState::new(vec![root.clone()]);
        panel.set_enabled("Coin Pack", false, false).unwrap();
        // New file appears; rescan keeps the toggle and lists the new mod.
        write(&root.join("scripts/extra.lua"), "-- extra");
        panel.rescan();
        assert_eq!(panel.entries().len(), 2);
        let coin = panel
            .entries()
            .iter()
            .find(|e| e.manifest.name == "Coin Pack")
            .unwrap();
        assert!(!coin.manifest.enabled, "toggle must survive rescan");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rescan_does_not_transfer_enabled_safe_toggle_to_native_mod() {
        let root = tmp_root("rescan-native-upgrade");
        let manifest_path = root.join("mods/example/manifest.json");
        write(&manifest_path, &json_manifest("Example"));
        let mut panel = ModsPanelState::new(vec![root.clone()]);
        assert!(panel.entries()[0].manifest.enabled);

        write(&manifest_path, &native_manifest("Example"));
        panel.rescan();

        let native = panel
            .entries()
            .iter()
            .find(|entry| entry.manifest.name == "Example")
            .expect("replacement native mod should be detected");
        assert!(native.manifest.requires_opt_in());
        assert!(!native.manifest.enabled);
        assert!(panel.registry.enabled_native().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn install_pack_file_installs_and_rescans() {
        let root = tmp_root("install-pack");
        let mods_dir = root.join("mods");
        std::fs::create_dir_all(&mods_dir).unwrap();
        let pack_path = root.join("download.sbmod");
        std::fs::write(&pack_path, pack_bytes(&json_manifest("Pack Mod"))).unwrap();
        let mut panel = ModsPanelState::new(vec![root.clone()]);
        assert!(panel.entries().is_empty());
        let entry = panel
            .install_pack_file(&pack_path, &mods_dir, false)
            .unwrap();
        assert_eq!(entry.manifest.name, "Pack Mod");
        assert!(mods_dir.join("Pack-Mod").join("manifest.json").exists());
        assert!(mods_dir.join("Pack-Mod").join("assets/coin.png").exists());
        assert!(panel
            .entries()
            .iter()
            .any(|e| e.manifest.name == "Pack Mod"));
        // Second install without overwrite is refused.
        assert!(panel
            .install_pack_file(&pack_path, &mods_dir, false)
            .is_err());
        assert!(panel.install_pack_file(&pack_path, &mods_dir, true).is_ok());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn watcher_poll_detects_new_file_without_restart() {
        let root = tmp_root("watcher-poll");
        std::fs::create_dir_all(root.join("mods")).unwrap();
        let mut panel = ModsPanelState::new(vec![root.clone()]);
        assert_eq!(panel.entries().len(), 0);
        let mut watcher = ModWatcher::new();
        assert!(watcher.status().contains("polling"));
        // Drop a file in, poll, it appears — no restart.
        write(&root.join("mods/dropped.lua"), "-- dropped in live");
        // Note: .lua directly under mods/ (not scripts/) is also detected.
        let n = watcher.poll(&mut panel);
        assert_eq!(n, 1);
        assert_eq!(panel.entries()[0].manifest.name, "dropped");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn two_roots_merge_with_later_root_winning() {
        let engine = tmp_root("merge-engine");
        let project = tmp_root("merge-project");
        write(
            &engine.join("mods/shared/manifest.json"),
            &json_manifest("Shared"),
        );
        write(
            &project.join("mods/shared/manifest.json"),
            &r#"{"name": "Shared", "version": "2.0.0", "engine_version": "0.1.0",
                "kind": "mod", "source": "json"}"#,
        );
        let panel = ModsPanelState::new(vec![engine.clone(), project.clone()]);
        assert_eq!(panel.entries().len(), 1);
        assert_eq!(panel.entries()[0].manifest.version, "2.0.0");
        let _ = std::fs::remove_dir_all(&engine);
        let _ = std::fs::remove_dir_all(&project);
    }
}
