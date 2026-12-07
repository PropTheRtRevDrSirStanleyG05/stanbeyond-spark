//! Mod / addon / script support for the MCP server.
//!
//! Uses the `engine_core::mods` types (`ModManifest`, `JsonMod`,
//! `ModEntry`, `ModRegistry`) — the coordinator's types, not local
//! copies. This module adds what MCP needs on top of them:
//!
//! * **Detection** — scan `mods/`, `addons/`, `scripts/` (engine
//!   install + per-project equivalents; relative to the server's
//!   working directory by default) for `manifest.json` files, loose
//!   JSON-mod files, and `.lua` / `.bas` scripts.
//! * **Opt-in rule** — native (DLL/.so) mods are NEVER
//!   auto-enabled: detection forces `enabled = false`, and enabling
//!   one through MCP requires explicit `confirm: true` plus returns
//!   the trusted-code warning. The server never loads native code
//!   itself in v0.1; enabling only records the opt-in.
//!   (Windows .DLL / Linux .so only, per Stanley 2026-11-27.)
//! * **Sandboxed sources** — WASM, Lua, Basic, and JSON mods need no
//!   trust warning and no confirmation to enable; they are
//!   hot-reloadable. Detection covers loose `.wasm` (with an adjacent
//!   manifest), `.lua`, and `.basic` files.
//! * **Mod packs** — `.zip` / `.sbmod` bundles validated + installed
//!   with `engine_core::mods::ModPack::inspect` / `install_pack`
//!   (see the `install_mod_pack` MCP tool).
//! * **JSON-mod loading** — `JsonMod::from_json` validates the
//!   manifest + schema; this module additionally checks object-id
//!   collisions against the live scene, validates `material` members
//!   on mod objects, and applies objects + events atomically (nothing
//!   is applied on any error).

use engine_core::mods::{
    engine_version_compatible, JsonMod, ModEntry, ModKind, ModManifest, ModRegistry, ModSource,
    ENGINE_VERSION,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

use crate::SharedState;

/// Warning returned (and required to acknowledge) when a native mod is
/// enabled. Native plugins run with full process privileges.
pub const NATIVE_ENABLE_WARNING: &str = "TRUSTED NATIVE CODE WARNING: this mod is a native plugin (.dll / .so) that runs with full process privileges — it is NOT sandboxed. Only enable mods from authors you trust. The MCP server never loads native code itself in v0.1; enabling only records your opt-in for the engine/editor.";

/// Native library extensions. Windows .DLL / Linux .so only.
const NATIVE_EXTS: [&str; 2] = ["dll", "so"];

/// Decode standard base64 (used by `install_mod_pack`).
pub fn decode_base64(s: &str) -> Result<Vec<u8>, String> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    STANDARD
        .decode(s.trim())
        .map_err(|e| format!("Invalid base64 pack bytes: {e}"))
}

/// Default mod folders, relative to the server's working directory.
pub fn default_mod_dirs() -> Vec<PathBuf> {
    vec![
        PathBuf::from("mods"),
        PathBuf::from("addons"),
        PathBuf::from("scripts"),
    ]
}

fn read_manifest(path: &Path) -> Result<ModManifest, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read manifest: {e}"))?;
    let manifest: ModManifest =
        serde_json::from_str(&text).map_err(|e| format!("invalid manifest JSON: {e}"))?;
    manifest.validate()?;
    Ok(manifest)
}

fn has_adjacent_plugin(manifest_path: &Path, file_name: &str) -> bool {
    let Some(stem) = file_name.strip_suffix(".manifest.json") else {
        return false;
    };
    let Some(parent) = manifest_path.parent() else {
        return false;
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let plugin = entry.path();
        plugin.is_file()
            && plugin.file_stem().and_then(|value| value.to_str()) == Some(stem)
            && plugin
                .extension()
                .and_then(|extension| extension.to_str())
                .map(|extension| {
                    NATIVE_EXTS
                        .iter()
                        .any(|supported| extension.eq_ignore_ascii_case(supported))
                        || extension == "wasm"
                })
                .unwrap_or(false)
    })
}

/// Scan folders for mods. Returns `(entries, scan_errors)`; a bad
/// manifest or a native library without a manifest is reported in
/// `scan_errors`, never silently dropped. Missing folders are skipped.
pub fn scan_mod_dirs(dirs: &[PathBuf]) -> (Vec<ModEntry>, Vec<String>) {
    let mut entries: Vec<ModEntry> = Vec::new();
    let mut errors: Vec<String> = Vec::new();

    for dir in dirs {
        let folder = dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| dir.to_string_lossy().to_string());
        let read = match std::fs::read_dir(dir) {
            Ok(r) => r,
            Err(_) => continue, // missing folder: not an error
        };
        for ent in read.flatten() {
            let path = ent.path();
            let fname = ent.file_name().to_string_lossy().to_string();
            let is_native_library = path
                .extension()
                .and_then(|extension| extension.to_str())
                .map(|extension| {
                    NATIVE_EXTS
                        .iter()
                        .any(|supported| extension.eq_ignore_ascii_case(supported))
                })
                .unwrap_or(false);
            if path.is_dir() {
                let manifest_path = path.join("manifest.json");
                if manifest_path.is_file() {
                    match read_manifest(&manifest_path) {
                        Ok(mut m) => {
                            if m.requires_opt_in() {
                                m.enabled = false; // never auto-enable native
                            }
                            entries.push(ModEntry {
                                manifest: m,
                                folder: folder.clone(),
                                path: path.to_string_lossy().to_string(),
                            });
                        }
                        Err(e) => errors.push(format!("{}: {e}", manifest_path.display())),
                    }
                }
                continue;
            }
            if fname == "manifest.json" || fname.ends_with(".manifest.json") {
                if has_adjacent_plugin(&path, &fname) {
                    continue;
                }
                match read_manifest(&path) {
                    Ok(mut m) => {
                        if m.requires_opt_in() {
                            m.enabled = false;
                        }
                        entries.push(ModEntry {
                            manifest: m,
                            folder: folder.clone(),
                            path: path.to_string_lossy().to_string(),
                        });
                    }
                    Err(e) => errors.push(format!("{}: {e}", path.display())),
                }
            } else if fname.ends_with(".json") {
                match std::fs::read_to_string(&path) {
                    Ok(text) => {
                        let looks_like_mod = text.contains("\"manifest\"");
                        match JsonMod::from_json(&text) {
                            Ok(jm) => entries.push(ModEntry {
                                manifest: jm.manifest,
                                folder: folder.clone(),
                                path: path.to_string_lossy().to_string(),
                            }),
                            Err(e) => {
                                if looks_like_mod {
                                    errors.push(format!("{}: {e}", path.display()));
                                }
                            }
                        }
                    }
                    Err(e) => errors.push(format!("{}: cannot read: {e}", path.display())),
                }
            } else if fname.ends_with(".lua")
                || fname.ends_with(".basic")
                || fname.ends_with(".bas")
            {
                // Sandboxed scripts: Lua (.lua), STANBEYOND Basic (.basic,
                // plus the classic .bas spelling). Hot-reloadable, no opt-in.
                let source = if fname.ends_with(".lua") {
                    ModSource::Lua
                } else {
                    ModSource::Basic
                };
                let stem = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| fname.clone());
                entries.push(ModEntry {
                    manifest: ModManifest {
                        name: stem,
                        version: "0.1.0".to_string(),
                        engine_version: ENGINE_VERSION.to_string(),
                        kind: ModKind::Script,
                        source,
                        entry_point: None,
                        library: None,
                        permissions: vec![],
                        description: format!("Script file {fname}"),
                        enabled: true,
                    },
                    folder: folder.clone(),
                    path: path.to_string_lossy().to_string(),
                });
            } else if is_native_library || fname.ends_with(".wasm") {
                // Native library (.dll/.so) or sandboxed WASM plugin:
                // both need an adjacent <name>.manifest.json to be
                // detected as a mod.
                let stem = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| fname.clone());
                let adjacent = path.with_file_name(format!("{stem}.manifest.json"));
                if adjacent.is_file() {
                    match read_manifest(&adjacent) {
                        Ok(mut m) => {
                            if m.requires_opt_in() {
                                m.enabled = false;
                            }
                            entries.push(ModEntry {
                                manifest: m,
                                folder: folder.clone(),
                                path: path.to_string_lossy().to_string(),
                            });
                        }
                        Err(e) => errors.push(format!("{}: {e}", adjacent.display())),
                    }
                } else {
                    errors.push(format!(
                        "{}: plugin file without a {stem}.manifest.json alongside — cannot be enabled",
                        path.display()
                    ));
                }
            }
        }
    }
    (entries, errors)
}

/// One detected mod, as returned by `list_mods`.
pub fn mod_entry_json(entry: &ModEntry) -> Value {
    json!({
        "name": entry.manifest.name,
        "kind": entry.manifest.kind,
        "source": entry.manifest.source,
        "folder": entry.folder,
        "path": entry.path,
        "enabled": entry.manifest.enabled,
        "version": entry.manifest.version,
        "engine_version": entry.manifest.engine_version,
        "compatible": engine_version_compatible(&entry.manifest.engine_version),
        "requires_opt_in": entry.manifest.requires_opt_in(),
        "sandboxed": entry.manifest.source.is_sandboxed(),
        "hot_reloadable": entry.manifest.source.is_hot_reloadable(),
        "entry_point": entry.manifest.entry_point,
        "library": entry.manifest.library,
        "permissions": entry.manifest.permissions,
        "description": entry.manifest.description,
    })
}

/// Normalize object `kind` spellings in a raw JSON-mod document.
/// `engine_core::ObjectKind` serializes as `sprite2d` / `model3d` /
/// `box3d` (serde snake_case), but the documented vocabulary — and
/// what `create_object` accepts — is `sprite_2d` / `model_3d` /
/// `box_3d`. Accept both spellings in JSON mods by rewriting the
/// aliases to serde's form before `JsonMod::from_json` validates.
/// Unknown kinds pass through untouched so `from_json` still reports
/// them with a readable error.
fn normalize_mod_object_kinds(raw: &mut Value) {
    if let Some(objects) = raw.get_mut("objects").and_then(|o| o.as_array_mut()) {
        for obj in objects {
            if let Some(kind) = obj
                .get("kind")
                .and_then(|k| k.as_str())
                .map(|s| s.to_string())
            {
                let norm = match kind.as_str() {
                    "sprite_2d" | "sprite" => "sprite2d",
                    "model_3d" | "model" => "model3d",
                    "box_3d" | "box" => "box3d",
                    _ => continue,
                };
                obj["kind"] = Value::String(norm.to_string());
            }
        }
    }
}

/// Validate + load a JSON mod file into the live scene, atomically.
/// Returns what was added, or a readable validation error (nothing is
/// applied on error).
pub fn apply_json_mod(state: &SharedState, path: &str) -> Result<Value, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("Cannot read JSON mod file \"{path}\": {e}"))?;
    let mut raw: Value = serde_json::from_str(&text)
        .map_err(|e| format!("Invalid JSON mod \"{path}\": not valid JSON: {e}"))?;

    // Materials are typed `GameObject.material` fields now, so serde
    // validates their shape in `from_json` below. Check first anyway,
    // from the raw document, so a non-object material gets a readable
    // error naming the object instead of a raw serde message.
    let mut material_count = 0usize;
    if let Some(objects) = raw.get("objects").and_then(|o| o.as_array()) {
        for obj in objects {
            if let Some(mat) = obj.get("material") {
                if !mat.is_object() {
                    let id = obj
                        .get("id")
                        .and_then(|i| i.as_str())
                        .unwrap_or("<unknown>");
                    return Err(format!(
                        "Invalid JSON mod \"{path}\": object \"{id}\": \"material\" must be an object"
                    ));
                }
                material_count += 1;
            }
        }
    }

    let jm = {
        normalize_mod_object_kinds(&mut raw);
        let normalized = serde_json::to_string(&raw)
            .map_err(|e| format!("Invalid JSON mod \"{path}\": cannot re-encode: {e}"))?;
        JsonMod::from_json(&normalized)?
    };

    let mut s = state
        .lock()
        .map_err(|e| format!("State lock poisoned: {e}"))?;

    // Collision checks (inside the lock, before applying anything).
    let mut seen: Vec<&str> = Vec::new();
    for obj in &jm.objects {
        if seen.contains(&obj.id.as_str()) {
            return Err(format!(
                "Invalid JSON mod \"{path}\": duplicate object id \"{}\" inside the mod",
                obj.id
            ));
        }
        seen.push(obj.id.as_str());
        if s.scene.objects.iter().any(|o| o.id == obj.id) {
            return Err(format!(
                "Invalid JSON mod \"{path}\": object id \"{}\" already exists in the scene — refusing to overwrite",
                obj.id
            ));
        }
    }

    let behaviours_applied = jm
        .objects
        .iter()
        .filter(|o| {
            o.behaviours.platformer
                || o.behaviours.top_down_movement
                || o.behaviours.draggable
                || o.behaviours.physics
                || o.behaviours.tween
                || o.behaviours.pathfinding
        })
        .count();
    let object_ids: Vec<String> = jm.objects.iter().map(|o| o.id.clone()).collect();
    let object_count = jm.objects.len();
    let event_count = jm.events.len();

    for obj in jm.objects {
        s.scene.objects.push(obj);
    }
    for event in jm.events {
        s.scene.events.push(event);
    }

    // Register the loaded mod (enabled: it was just applied).
    let folder = Path::new(path)
        .parent()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "mods".to_string());
    let mut manifest = jm.manifest.clone();
    manifest.enabled = true;
    s.mods.add(ModEntry {
        manifest,
        folder,
        path: path.to_string(),
    });

    Ok(json!({
        "mod": jm.manifest.name,
        "path": path,
        "loaded": {
            "objects": object_count,
            "events": event_count,
            "behaviours_applied": behaviours_applied,
            "materials": material_count,
        },
        "object_ids": object_ids,
        "note": "Materials are parsed into each object's material field (GameObject carries material in engine-core v0.1).",
    }))
}

/// Re-scan helper used by `EngineState::rescan_mods`: preserves the
/// enabled state of mods the user already toggled this session, and
/// keeps entries that were registered from outside the scanned
/// folders (e.g. a JSON mod loaded by path) — a rescan must not drop
/// those. A scanned-folder mod that vanished from disk is dropped.
pub fn rescan_preserving_enabled(registry: &mut ModRegistry, dirs: &[PathBuf]) -> Vec<String> {
    let saved: Vec<ModEntry> = registry.entries.clone();
    let (entries, errors) = scan_mod_dirs(dirs);
    *registry = ModRegistry::new();
    for e in entries {
        registry.add(e);
    }
    for old in saved {
        if let Some(current) = registry
            .entries
            .iter_mut()
            .find(|e| e.manifest.name == old.manifest.name)
        {
            // Still on disk: restore the toggled enabled state.
            // (A native mod that is enabled here was explicitly opted
            // in, so restoring it is correct.)
            current.manifest.enabled = old.manifest.enabled;
        } else if !is_under_dirs(&old.path, dirs) {
            registry.add(old);
        }
    }
    errors
}

fn is_under_dirs(path: &str, dirs: &[PathBuf]) -> bool {
    let p = Path::new(path);
    dirs.iter().any(|d| p.starts_with(d))
}
