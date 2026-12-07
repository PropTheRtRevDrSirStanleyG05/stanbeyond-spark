//! Per-platform build presets: mobile low / desktop ultra / web
//! balanced, auto-applied per export target.
//!
//! The editor's export dropdown picks a target; the packaging layer
//! asks this crate for the matching preset and applies its settings
//! (quality mode, lighting tier, frame-gen mode, shadow resolution,
//! texture budget, target fps) to the exported game. The user can
//! override any preset in the editor — an explicit override always
//! wins over auto-apply ([`apply`]).
//!
//! ## Editor / packaging seam
//!
//! - Editor export panel: target dropdown -> [`ExportTarget`],
//!   preset preview -> [`preset_for_target`], override checkboxes ->
//!   [`BuildPreset`] passed as `override_preset` to [`apply`].
//! - Packaging scripts (`packaging/`, owned by the packaging
//!   worker) MUST read the preset before building: the preset is
//!   serialised to JSON ([`BuildPreset`] is serde) and the scripts
//!   apply `texture_budget_mb` (asset downscale budget),
//!   `shadow_resolution_px`, `target_fps`, `lighting_tier`, and
//!   `frame_gen_mode` to the exported game's config. The exact
//!   script hook is `preset.json` next to the export config — see
//!   the README. This crate never runs a build itself.
//! - The lighting tier / frame-gen enums here are intentionally
//!   local copies of the engine-core concepts (`QualityMode` /
//!   `LightingTier` / `FrameGenMode` in `crates/engine-core`): this
//!   crate may not depend on engine-core's scene types, and the
//!   packaging layer maps them back when it writes the game config.
//!   Keep the variant names in sync with engine-core.

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PresetError {
    #[error("unknown export target '{0}' (expected one of: exe, deb, appimage, apk, html)")]
    UnknownTarget(String),
    #[error("serde error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// Where the game is being exported to. The editor's export
/// dropdown offers exactly these five; no macOS target exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportTarget {
    /// Windows .EXE.
    Exe,
    /// Linux .deb.
    Deb,
    /// Linux AppImage.
    AppImage,
    /// Android .APK.
    Apk,
    /// HTML (WASM) export.
    Html,
}

impl ExportTarget {
    /// Parse a target name from the export dropdown / CLI
    /// (`exe`, `deb`, `appimage`, `apk`, `html`, case-insensitive;
    /// `app-image` and `windows`/`linux` aliases accepted).
    pub fn parse(s: &str) -> Result<Self, PresetError> {
        match s.trim().to_ascii_lowercase().as_str() {
            "exe" | "windows" | "win" => Ok(ExportTarget::Exe),
            "deb" | "debian" => Ok(ExportTarget::Deb),
            "appimage" | "app-image" | "linux" => Ok(ExportTarget::AppImage),
            "apk" | "android" => Ok(ExportTarget::Apk),
            "html" | "web" | "wasm" => Ok(ExportTarget::Html),
            other => Err(PresetError::UnknownTarget(other.to_string())),
        }
    }
    /// The preset family this target auto-applies (see [`preset_for_target`]).
    pub fn preset_name(&self) -> &'static str {
        match self {
            ExportTarget::Exe | ExportTarget::Deb | ExportTarget::AppImage => "Desktop Ultra",
            ExportTarget::Apk => "Mobile Low",
            ExportTarget::Html => "Web Balanced",
        }
    }
}

/// Overall quality mode for the exported game (editor dropdown).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QualityMode {
    Low,
    Balanced,
    Ultra,
}

/// Lighting tier for the exported game. Mirrors engine-core's
/// `LightingTier` names (see module docs): raster PBR, RT shadows +
/// reflections, RT global illumination, full path tracing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LightingTier {
    #[serde(rename = "raster_pbr")]
    Raster,
    #[serde(rename = "ray_traced_shadows_reflections")]
    RtShadowsReflections,
    #[serde(rename = "ray_traced_global_illumination")]
    RtGlobalIllumination,
    FullPathTracing,
}

/// Frame-generation mode for the exported game. Mirrors
/// engine-core's `FrameGenMode` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameGenMode {
    Off,
    Fsr,
    Dlss,
    Auto,
}

/// One full build preset: every setting the packaging layer needs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BuildPreset {
    pub name: String,
    pub target: ExportTarget,
    pub quality: QualityMode,
    pub lighting_tier: LightingTier,
    pub frame_gen_mode: FrameGenMode,
    /// Shadow-map resolution in px per side (0 = shadows off).
    pub shadow_resolution_px: u32,
    /// Texture budget in MB for the exported game (packaging
    /// downscales / drops mip levels to fit).
    pub texture_budget_mb: u32,
    /// Target frame rate the exported game aims for.
    pub target_fps: u32,
}

impl BuildPreset {
    /// Mobile Low: Android phones. Raster only, no frame gen,
    /// small shadows, tight texture budget, 30 fps target.
    pub fn mobile_low() -> Self {
        Self {
            name: "Mobile Low".to_string(),
            target: ExportTarget::Apk,
            quality: QualityMode::Low,
            lighting_tier: LightingTier::Raster,
            frame_gen_mode: FrameGenMode::Off,
            shadow_resolution_px: 512,
            texture_budget_mb: 256,
            target_fps: 30,
        }
    }
    /// Desktop Ultra: Windows/Linux native. Full path tracing where
    /// the hardware supports it (graceful raster fallback — the
    /// engine picks the highest tier the hardware supports),
    /// frame-gen Auto (FSR on AMD/any, DLSS on RTX), 4K shadows,
    /// 60 fps target.
    pub fn desktop_ultra() -> Self {
        Self {
            name: "Desktop Ultra".to_string(),
            target: ExportTarget::Exe,
            quality: QualityMode::Ultra,
            lighting_tier: LightingTier::FullPathTracing,
            frame_gen_mode: FrameGenMode::Auto,
            shadow_resolution_px: 4096,
            texture_budget_mb: 4096,
            target_fps: 60,
        }
    }
    /// Web Balanced: HTML/WASM export. Raster + RT shadows where
    /// the browser supports them, no frame gen (not available in
    /// WebGPU browsers in v0.1), 30 fps target.
    pub fn web_balanced() -> Self {
        Self {
            name: "Web Balanced".to_string(),
            target: ExportTarget::Html,
            quality: QualityMode::Balanced,
            lighting_tier: LightingTier::RtShadowsReflections,
            frame_gen_mode: FrameGenMode::Off,
            shadow_resolution_px: 1024,
            texture_budget_mb: 512,
            target_fps: 30,
        }
    }
    /// All three presets, in dropdown order.
    pub fn all() -> Vec<Self> {
        vec![
            Self::mobile_low(),
            Self::desktop_ultra(),
            Self::web_balanced(),
        ]
    }
    /// Dropdown-friendly option list: (name, one-line summary).
    pub fn options() -> Vec<(String, String)> {
        Self::all()
            .into_iter()
            .map(|p| {
                let summary = format!(
                    "{:?} quality, {:?} lighting, {:?} frame-gen, {} fps",
                    p.quality, p.lighting_tier, p.frame_gen_mode, p.target_fps
                );
                (p.name, summary)
            })
            .collect()
    }
}

/// Auto-apply: the preset for an export target.
/// exe/deb/appimage -> Desktop Ultra, apk -> Mobile Low,
/// html -> Web Balanced. The returned preset's `target` is set to
/// the requested target (so a .deb gets the Desktop Ultra settings
/// with `target: deb`, not `target: exe`).
pub fn preset_for_target(target: ExportTarget) -> BuildPreset {
    let mut preset = match target {
        ExportTarget::Exe | ExportTarget::Deb | ExportTarget::AppImage => {
            BuildPreset::desktop_ultra()
        }
        ExportTarget::Apk => BuildPreset::mobile_low(),
        ExportTarget::Html => BuildPreset::web_balanced(),
    };
    preset.target = target;
    preset
}

/// Auto-apply from a target name string (unknown name = clean error).
pub fn preset_for_target_name(name: &str) -> Result<BuildPreset, PresetError> {
    Ok(preset_for_target(ExportTarget::parse(name)?))
}

/// Resolve the preset for an export: an explicit user override
/// always wins over auto-apply; otherwise the target's preset.
pub fn apply(target: ExportTarget, override_preset: Option<BuildPreset>) -> BuildPreset {
    match override_preset {
        Some(p) => p,
        None => preset_for_target(target),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_export_target_maps_to_the_right_preset() {
        assert_eq!(preset_for_target(ExportTarget::Apk).name, "Mobile Low");
        assert_eq!(preset_for_target(ExportTarget::Html).name, "Web Balanced");
        for t in [ExportTarget::Exe, ExportTarget::Deb, ExportTarget::AppImage] {
            let p = preset_for_target(t);
            assert_eq!(p.name, "Desktop Ultra", "target {t:?}");
            assert_eq!(p.target, t, "preset target must be the requested target");
        }
        // Preset contents pin the documented values.
        let m = preset_for_target(ExportTarget::Apk);
        assert_eq!(m.quality, QualityMode::Low);
        assert_eq!(m.lighting_tier, LightingTier::Raster);
        assert_eq!(m.frame_gen_mode, FrameGenMode::Off);
        assert_eq!(m.shadow_resolution_px, 512);
        assert_eq!(m.texture_budget_mb, 256);
        assert_eq!(m.target_fps, 30);
        let d = preset_for_target(ExportTarget::Exe);
        assert_eq!(d.lighting_tier, LightingTier::FullPathTracing);
        assert_eq!(d.frame_gen_mode, FrameGenMode::Auto);
        assert_eq!(d.shadow_resolution_px, 4096);
        assert_eq!(d.target_fps, 60);
        let w = preset_for_target(ExportTarget::Html);
        assert_eq!(w.lighting_tier, LightingTier::RtShadowsReflections);
        assert_eq!(w.texture_budget_mb, 512);
    }

    #[test]
    fn override_wins_over_auto_apply() {
        let mut custom = BuildPreset::mobile_low();
        custom.target_fps = 120;
        custom.name = "My Custom".to_string();
        let got = apply(ExportTarget::Exe, Some(custom.clone()));
        assert_eq!(got.name, "My Custom");
        assert_eq!(got.target_fps, 120);
        // No override: auto-apply.
        assert_eq!(apply(ExportTarget::Exe, None).name, "Desktop Ultra");
        assert_eq!(apply(ExportTarget::Apk, None).name, "Mobile Low");
    }

    #[test]
    fn preset_serde_round_trips() {
        for p in BuildPreset::all() {
            let json = serde_json::to_string(&p).unwrap();
            let back: BuildPreset = serde_json::from_str(&json).unwrap();
            assert_eq!(p, back);
        }
        // Target serialises as lowercase, matching the dropdown values.
        let json = serde_json::to_string(&ExportTarget::AppImage).unwrap();
        assert_eq!(json, "\"appimage\"");
    }

    #[test]
    fn lighting_tier_serde_names_match_engine_core() {
        let cases = [
            (LightingTier::Raster, "\"raster_pbr\""),
            (
                LightingTier::RtShadowsReflections,
                "\"ray_traced_shadows_reflections\"",
            ),
            (
                LightingTier::RtGlobalIllumination,
                "\"ray_traced_global_illumination\"",
            ),
            (LightingTier::FullPathTracing, "\"full_path_tracing\""),
        ];
        for (tier, expected) in cases {
            assert_eq!(serde_json::to_string(&tier).unwrap(), expected);
            assert_eq!(
                serde_json::from_str::<LightingTier>(expected).unwrap(),
                tier
            );
        }
    }

    #[test]
    fn unknown_target_returns_clean_error() {
        assert!(matches!(
            ExportTarget::parse("macos"),
            Err(PresetError::UnknownTarget(_))
        ));
        assert!(matches!(
            ExportTarget::parse(""),
            Err(PresetError::UnknownTarget(_))
        ));
        assert!(matches!(
            preset_for_target_name("ps5"),
            Err(PresetError::UnknownTarget(_))
        ));
        // Aliases and case are accepted.
        assert_eq!(ExportTarget::parse("APK").unwrap(), ExportTarget::Apk);
        assert_eq!(
            ExportTarget::parse("app-image").unwrap(),
            ExportTarget::AppImage
        );
        assert_eq!(ExportTarget::parse("web").unwrap(), ExportTarget::Html);
        assert_eq!(preset_for_target_name("deb").unwrap().name, "Desktop Ultra");
    }

    #[test]
    fn preset_options_list_all_three() {
        let opts = BuildPreset::options();
        assert_eq!(opts.len(), 3);
        assert!(opts.iter().any(|(n, _)| n == "Mobile Low"));
        assert!(opts.iter().any(|(n, _)| n == "Desktop Ultra"));
        assert!(opts.iter().any(|(n, _)| n == "Web Balanced"));
        // Every option summary names its fps target.
        assert!(opts.iter().all(|(_, s)| s.contains("fps")));
    }
}
