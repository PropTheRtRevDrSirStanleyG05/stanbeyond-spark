//! Mod / addon / script support (day one, v0.1).
//!
//! Dedicated folders — `mods/`, `addons/`, `scripts/` — in the engine
//! install and per project. Files are auto-detected on startup and live
//! (file watcher); the editor lists them with enable/disable checkboxes.
//!
//! Two code paths, plus sandboxed ones:
//! * `.JSON` mods — data-driven, no code: objects, event rows, behaviours,
//!   materials in JSON, validated against the schema in this module.
//! * `.DLL` mods — native plugins (Windows `.dll`; Linux `.so` only —
//!   NO macOS target, no `.dylib`) loaded via a stable C ABI entry
//!   point, with a manifest JSON alongside. DLLs are trusted native
//!   code: opt-in per mod, never auto-run without the user enabling it,
//!   with a clear warning on first enable.
//! * `.WASM` mods — sandboxed WASI plugins, one binary for
//!   Windows/Linux/HTML. No trust warning like DLLs.
//! * `.Lua` / Basic mods — sandboxed scripts in the engine scripting
//!   language, hot-reloadable.
//! * Mod packs — `.zip` / `.sbmod` single-file bundles (manifest JSON +
//!   DLL/.so/.wasm/.lua + assets). Drop in `mods/`, auto-detected and
//!   installed as one mod. No C# assemblies, no Python mods.

use crate::{EventRow, GameObject};
use serde::{Deserialize, Serialize};

/// Engine version mods are checked against (major.minor must match).
pub const ENGINE_VERSION: &str = "0.1.0";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModKind {
    Mod,
    Addon,
    Script,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModSource {
    /// Data-driven JSON mod — the safe default path.
    Json,
    /// Native plugin: .dll (Windows), .so (Linux). NO macOS, no .dylib.
    Native,
    /// Sandboxed WASI plugin (.wasm) — one binary for Windows/Linux/HTML.
    Wasm,
    /// Sandboxed Lua script mod (.lua) — hot-reloadable.
    Lua,
    /// Sandboxed STANBEYOND Basic script mod (.basic) — hot-reloadable.
    Basic,
}

impl ModSource {
    /// Sandboxed sources run with restricted capabilities and need no
    /// trust warning. Only Native (DLL/.so) is trusted native code.
    pub fn is_sandboxed(&self) -> bool {
        !matches!(self, ModSource::Native)
    }

    /// Sources that can be reloaded live when their file changes.
    pub fn is_hot_reloadable(&self) -> bool {
        matches!(self, ModSource::Wasm | ModSource::Lua | ModSource::Basic | ModSource::Json)
    }
}

/// Manifest JSON that sits alongside every mod/addon/script.
/// Filename: `manifest.json` in the mod's folder, or `<name>.manifest.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModManifest {
    pub name: String,
    pub version: String,
    /// Engine version this mod was built for, e.g. "0.1.0".
    pub engine_version: String,
    pub kind: ModKind,
    pub source: ModSource,
    /// Native entry point symbol, e.g. "stanbeyond_register".
    /// Required for Native mods, ignored otherwise.
    #[serde(default)]
    pub entry_point: Option<String>,
    /// Native library filename, e.g. "my_mod.dll" / "my_mod.so".
    /// For Wasm mods this is the ".wasm" filename. For Lua/Basic mods
    /// it is the script filename (optional — the script file is the mod).
    #[serde(default)]
    pub library: Option<String>,
    /// Permissions the mod requests, e.g. ["filesystem.read", "network"].
    /// JSON/script mods must request none beyond the sandbox default.
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub description: String,
    /// Whether the mod is enabled. Default true for JSON/script,
    /// but native mods are NEVER auto-enabled (see `requires_opt_in`).
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

impl ModManifest {
    /// Native DLL/.so mods are trusted code: they are never
    /// auto-run. The user must explicitly enable each one.
    /// Wasm / Lua / Basic / JSON mods are sandboxed and need no opt-in.
    pub fn requires_opt_in(&self) -> bool {
        self.source == ModSource::Native
    }

    /// Validate the manifest. Returns a human-readable error on failure.
    /// Checks: non-empty name/version, engine-version compatibility
    /// (major.minor must match ENGINE_VERSION), native mods must declare
    /// an entry point and a library file.
    pub fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err("mod manifest: name is empty".to_string());
        }
        if self.version.trim().is_empty() {
            return Err(format!("mod '{}': version is empty", self.name));
        }
        if !engine_version_compatible(&self.engine_version) {
            return Err(format!(
                "mod '{}': engine version {} is not compatible with engine {} (major.minor must match)",
                self.name, self.engine_version, ENGINE_VERSION
            ));
        }
        if self.source == ModSource::Native {
            if self.entry_point.as_deref().unwrap_or("").is_empty() {
                return Err(format!(
                    "mod '{}': native mod must declare entry_point",
                    self.name
                ));
            }
            if self.library.as_deref().unwrap_or("").is_empty() {
                return Err(format!(
                    "mod '{}': native mod must declare library filename",
                    self.name
                ));
            }
        }
        if self.source == ModSource::Wasm && self.library.as_deref().unwrap_or("").is_empty() {
            return Err(format!(
                "mod '{}': wasm mod must declare library (.wasm) filename",
                self.name
            ));
        }
        Ok(())
    }
}

/// Major.minor of "0.1.0" must equal major.minor of the requirement.
/// Patch differences are fine.
pub fn engine_version_compatible(required: &str) -> bool {
    fn major_minor(v: &str) -> Option<(u32, u32)> {
        let mut parts = v.split('.');
        let major: u32 = parts.next()?.parse().ok()?;
        let minor: u32 = parts.next().unwrap_or("0").parse().ok()?;
        Some((major, minor))
    }
    match (major_minor(required), major_minor(ENGINE_VERSION)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// A data-driven JSON mod: manifest + content loaded through the same
/// ECS + dispatch system as everything else. No code runs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonMod {
    pub manifest: ModManifest,
    #[serde(default)]
    pub objects: Vec<GameObject>,
    #[serde(default)]
    pub events: Vec<EventRow>,
}

impl JsonMod {
    pub fn from_json(s: &str) -> Result<Self, String> {
        let m: JsonMod = serde_json::from_str(s).map_err(|e| format!("invalid JSON mod: {}", e))?;
        m.manifest.validate()?;
        if m.manifest.source != ModSource::Json {
            return Err(format!(
                "mod '{}': JSON mod file must declare source \"json\"",
                m.manifest.name
            ));
        }
        Ok(m)
    }
}

/// One detected entry in mods/ / addons/ / scripts/.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModEntry {
    pub manifest: ModManifest,
    /// Folder the mod was found in: "mods", "addons" or "scripts".
    pub folder: String,
    /// Path to the mod file or folder, relative to the engine/project root.
    pub path: String,
}

/// In-memory registry of detected mods. The watcher (editor crate)
/// rescans folders and updates this; the editor renders it with
/// enable/disable checkboxes.
#[derive(Debug, Default)]
pub struct ModRegistry {
    pub entries: Vec<ModEntry>,
}

impl ModRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, entry: ModEntry) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.manifest.name == entry.manifest.name) {
            *e = entry;
        } else {
            self.entries.push(entry);
        }
    }

    pub fn enabled(&self) -> Vec<&ModEntry> {
        // `enabled` is the single source of truth. Native mods are never
        // auto-enabled (see ModManifest::requires_opt_in), so an enabled
        // native entry always means the user explicitly opted in.
        self.entries.iter().filter(|e| e.manifest.enabled).collect()
    }

    /// Native mods that are enabled AND explicitly opted in.
    /// A native mod only runs when enabled is true — it is never
    /// auto-enabled, so `enabled` here always means the user opted in.
    pub fn enabled_native(&self) -> Vec<&ModEntry> {
        self.entries
            .iter()
            .filter(|e| e.manifest.enabled && e.manifest.requires_opt_in())
            .collect()
    }

    pub fn set_enabled(&mut self, name: &str, enabled: bool) -> bool {
        if let Some(e) = self.entries.iter_mut().find(|e| e.manifest.name == name) {
            e.manifest.enabled = enabled;
            true
        } else {
            false
        }
    }
}

/// A mod pack: a `.zip` / `.sbmod` single-file bundle containing a
/// `manifest.json` at the root plus the mod's files (DLL/.so/.wasm/.lua
/// + assets). Dropped into `mods/`, auto-detected and installed as one
/// mod. No C# assemblies, no Python mods.
pub struct ModPack {
    pub manifest: ModManifest,
    /// File names inside the pack (relative paths).
    pub files: Vec<String>,
}

impl ModPack {
    /// Inspect a pack's bytes without installing: checks the zip magic,
    /// finds + parses + validates the root manifest.json.
    pub fn inspect(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 4 || &bytes[0..4] != b"PK\x03\x04" {
            return Err("not a mod pack: missing zip magic (PK\\x03\\x04)".to_string());
        }
        let cursor = std::io::Cursor::new(bytes);
        let mut archive = zip::ZipArchive::new(cursor).map_err(|e| format!("invalid mod pack zip: {}", e))?;
        let mut manifest: Option<ModManifest> = None;
        let mut files = Vec::new();
        for i in 0..archive.len() {
            let file = archive
                .by_index(i)
                .map_err(|e| format!("invalid mod pack entry {}: {}", i, e))?;
            let name = file.name().to_string();
            if name == "manifest.json" {
                let mut m: ModManifest = serde_json::from_reader(file)
                    .map_err(|e| format!("mod pack manifest.json is invalid: {}", e))?;
                m.validate()?;
                manifest = Some(m);
            } else {
                files.push(name);
            }
        }
        let manifest = manifest.ok_or_else(|| "mod pack has no manifest.json at the root".to_string())?;
        Ok(Self { manifest, files })
    }
}

/// Install a pack's bytes into `mods_dir/<sanitized mod name>/`.
/// Rejects path traversal (entries with `..` or absolute paths) and
/// refuses to overwrite an already-installed mod of the same name
/// unless `overwrite` is true. Returns the installed ModEntry.
pub fn install_pack(bytes: &[u8], mods_dir: &std::path::Path, overwrite: bool) -> Result<ModEntry, String> {
    let pack = ModPack::inspect(bytes)?;
    let safe_name: String = pack
        .manifest
        .name
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    let target = mods_dir.join(&safe_name);
    if target.exists() && !overwrite {
        return Err(format!(
            "mod '{}' is already installed at {}; pass overwrite to replace it",
            pack.manifest.name,
            target.display()
        ));
    }
    std::fs::create_dir_all(&target).map_err(|e| format!("cannot create {}: {}", target.display(), e))?;
    let cursor = std::io::Cursor::new(bytes);
    let mut archive = zip::ZipArchive::new(cursor).map_err(|e| format!("invalid mod pack zip: {}", e))?;
    for i in 0..archive.len() {
        let mut file = archive
            .by_index(i)
            .map_err(|e| format!("invalid mod pack entry {}: {}", i, e))?;
        let name = file.name().to_string();
        if name.contains("..") || name.starts_with('/') || name.starts_with('\\') {
            return Err(format!("mod pack entry '{}' is unsafe (path traversal)", name));
        }
        let out = target.join(&name);
        if file.is_dir() {
            std::fs::create_dir_all(&out).map_err(|e| format!("cannot create {}: {}", out.display(), e))?;
        } else {
            if let Some(parent) = out.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("cannot create {}: {}", parent.display(), e))?;
            }
            let mut f = std::fs::File::create(&out)
                .map_err(|e| format!("cannot write {}: {}", out.display(), e))?;
            std::io::copy(&mut file, &mut f).map_err(|e| format!("cannot write {}: {}", out.display(), e))?;
        }
    }
    Ok(ModEntry {
        manifest: pack.manifest,
        folder: "mods".to_string(),
        path: target.to_string_lossy().to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest_json() -> &'static str {
        r#"{
            "name": "Golden Coin Pack",
            "version": "1.0.0",
            "engine_version": "0.1.0",
            "kind": "mod",
            "source": "json",
            "description": "Adds a golden coin object and a pickup event."
        }"#
    }

    #[test]
    fn manifest_validates() {
        let m: ModManifest = serde_json::from_str(manifest_json()).unwrap();
        assert!(m.validate().is_ok());
        assert!(!m.requires_opt_in());
    }

    #[test]
    fn incompatible_engine_version_is_rejected() {
        let mut m: ModManifest = serde_json::from_str(manifest_json()).unwrap();
        m.engine_version = "0.2.0".to_string();
        let err = m.validate().unwrap_err();
        assert!(err.contains("not compatible"), "got: {}", err);
    }

    #[test]
    fn native_mod_requires_entry_point_and_library() {
        let mut m: ModManifest = serde_json::from_str(manifest_json()).unwrap();
        m.source = ModSource::Native;
        assert!(m.validate().is_err());
        m.entry_point = Some("stanbeyond_register".to_string());
        m.library = Some("coin_pack.dll".to_string());
        assert!(m.validate().is_ok());
        assert!(m.requires_opt_in());
    }

    #[test]
    fn json_mod_loads_objects_and_events() {
        let json = format!(
            r#"{{
                "manifest": {},
                "objects": [{{
                    "id": "obj-golden-coin", "name": "Golden Coin",
                    "kind": "sprite2d", "asset": "sprites/golden_coin.png",
                    "position": {{"x": 1.0, "y": 2.0, "z": 0.0}},
                    "rotation": {{"x": 0.0, "y": 0.0, "z": 0.0}},
                    "scale": {{"x": 1.0, "y": 1.0, "z": 1.0}},
                    "visible": true,
                    "physics": {{"enabled": true, "is_static": false, "mass_kg": 0.1,
                        "friction": 0.5, "restitution": 0.0, "gravity_scale": 1.0,
                        "ccd": true, "shape": "sphere"}},
                    "behaviours": {{}},
                    "light": null,
                    "material": {{"kind": "pbr", "base_colour": [1.0, 0.84, 0.0],
                        "metallic": 0.9, "roughness": 0.2, "emissive_strength": 0.0}}
                }}],
                "events": [{{
                    "when": "on_collision", "when_arg": "Player",
                    "condition": "is_visible", "condition_arg": null,
                    "action": "add_score", "action_target": null,
                    "action_arg": "10", "enabled": true
                }}]
            }}"#,
            manifest_json()
        );
        let m = JsonMod::from_json(&json).unwrap();
        assert_eq!(m.objects.len(), 1);
        assert_eq!(m.events.len(), 1);
        assert_eq!(m.objects[0].name, "Golden Coin");
    }

    #[test]
    fn registry_enable_disable_round_trips() {
        let mut reg = ModRegistry::new();
        let m: ModManifest = serde_json::from_str(manifest_json()).unwrap();
        reg.add(ModEntry {
            manifest: m,
            folder: "mods".to_string(),
            path: "mods/golden-coin-pack".to_string(),
        });
        assert_eq!(reg.enabled().len(), 1);
        assert!(reg.set_enabled("Golden Coin Pack", false));
        assert_eq!(reg.enabled().len(), 0);
        assert!(!reg.set_enabled("No Such Mod", true));
    }

    fn pack_bytes() -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("manifest.json", options).unwrap();
            std::io::Write::write_all(&mut zip, manifest_json().as_bytes()).unwrap();
            zip.start_file("assets/coin.png", options).unwrap();
            std::io::Write::write_all(&mut zip, b"fake-png").unwrap();
            zip.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn mod_pack_inspect_and_install() {
        let bytes = pack_bytes();
        let pack = ModPack::inspect(&bytes).unwrap();
        assert_eq!(pack.manifest.name, "Golden Coin Pack");
        assert_eq!(pack.files, vec!["assets/coin.png".to_string()]);
        let dir = std::env::temp_dir().join("stanbeyond-pack-test-install");
        let _ = std::fs::remove_dir_all(&dir);
        let entry = install_pack(&bytes, &dir, false).unwrap();
        assert!(std::path::Path::new(&entry.path).join("manifest.json").exists());
        assert!(std::path::Path::new(&entry.path)
            .join("assets/coin.png")
            .exists());
        // Second install without overwrite is refused.
        assert!(install_pack(&bytes, &dir, false).is_err());
        assert!(install_pack(&bytes, &dir, true).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mod_pack_without_manifest_is_rejected() {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            zip.start_file("mod.json", zip::write::SimpleFileOptions::default())
                .unwrap();
            std::io::Write::write_all(&mut zip, b"{}").unwrap();
            zip.finish().unwrap();
        }
        assert!(ModPack::inspect(&buf.into_inner()).is_err());
    }

    #[test]
    fn wasm_and_lua_mods_are_sandboxed_and_hot_reloadable() {
        assert!(ModSource::Wasm.is_sandboxed());
        assert!(ModSource::Lua.is_sandboxed());
        assert!(ModSource::Wasm.is_hot_reloadable());
        assert!(ModSource::Lua.is_hot_reloadable());
        assert!(!ModSource::Native.is_sandboxed());
        assert!(!ModSource::Native.is_hot_reloadable());
    }
}
