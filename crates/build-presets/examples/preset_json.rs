//! Resolve a build preset to JSON for the packaging scripts.
//!
//! Usage:
//!   cargo run -q -p build-presets --example preset_json -- <target> [override.json]
//!
//! `<target>` is one of exe, deb, appimage, apk, html (aliases accepted,
//! see `ExportTarget::parse`). With no override file the target's
//! auto-applied preset is printed; with an override file the override
//! wins (see `apply`). The JSON is written to stdout; the packaging
//! scripts save it as `preset.json` next to the export config and
//! apply `texture_budget_mb`, `shadow_resolution_px`, `target_fps`,
//! `lighting_tier` and `frame_gen_mode` to the exported game config.
//!
//! This example is the packaging seam's single source of truth — the
//! scripts never hard-code preset values, so they cannot drift from
//! `crates/build-presets/src/lib.rs`.

use std::fs;
use std::process::ExitCode;

use build_presets::{apply, BuildPreset, ExportTarget};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 || args.len() > 3 {
        eprintln!(
            "usage: preset_json <target> [override.json]\n  target: exe | deb | appimage | apk | html (aliases accepted)"
        );
        return ExitCode::from(2);
    }
    match run(&args[1], args.get(2).map(String::as_str)) {
        Ok(json) => {
            println!("{json}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("preset_json: {e}");
            ExitCode::from(1)
        }
    }
}

fn run(target_name: &str, override_path: Option<&str>) -> Result<String, String> {
    let target = ExportTarget::parse(target_name).map_err(|e| e.to_string())?;
    let override_preset: Option<BuildPreset> = match override_path {
        Some(path) => {
            let text = fs::read_to_string(path)
                .map_err(|e| format!("cannot read override file '{path}': {e}"))?;
            Some(serde_json::from_str(&text).map_err(|e| e.to_string())?)
        }
        None => None,
    };
    let preset = apply(target, override_preset);
    serde_json::to_string_pretty(&preset).map_err(|e| e.to_string())
}
