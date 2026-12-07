//! Build-presets panel (Round 4, item 34).
//!
//! Per-platform build presets — mobile low / desktop ultra / web
//! balanced, auto-applied per export target (see the
//! `build-presets` crate). This panel is the editor UI over an
//! export-target dropdown:
//!
//! - export target dropdown (exe / deb / appimage / apk / html —
//!   no macOS target exists),
//! - the auto-applied preset for that target (Mobile Low for apk,
//!   Desktop Ultra for exe/deb/appimage, Web Balanced for html),
//! - override dropdowns (quality / lighting tier / frame gen) —
//!   an explicit override always wins over auto-apply,
//! - "Write preset.json": writes the resolved preset as
//!   `preset.json` into the panel's output folder.
//!
//! ## The preset.json seam (byte-compatible with packaging)
//!
//! `packaging/common.sh` `resolve_preset` runs the build-presets
//! `preset_json` example (`cargo run -q -p build-presets
//! --example preset_json -- <target> [override.json]`) and saves
//! its stdout as `$OUT/preset.json`, then reads `name`,
//! `target_fps` and `lighting_tier` from it. This panel writes the
//! SAME file: the same [`build_presets::BuildPreset`] serialised
//! with the same `serde_json::to_string_pretty`, so the keys and
//! the values match the example's output exactly (verified by the
//! test below, which round-trips the written file back through
//! the crate). The panel never hard-codes preset values.
//!
//! ## Shell insertion (coordinator)
//!
//! ```rust,ignore
//! // crates/editor/src/state.rs — field on EditorState:
//! pub build_presets_panel: crate::panels::build_presets::BuildPresetsPanelState,
//! // EditorState::new — init (the app points it at the export
//! // output folder with set_output_dir when an export starts):
//! build_presets_panel: crate::panels::build_presets::BuildPresetsPanelState::default(),
//! // crates/editor/src/shell.rs — render_right, below the scripts
//! // panel:
//! .child(crate::panels::build_presets::render_build_presets_panel(cx, &self.editor.build_presets_panel))
//! ```

#[cfg(feature = "gpui")]
use crate::panels::render_panel;
use crate::panels::{Panel, PanelAction, PanelRow};
use build_presets::{
    apply, preset_for_target, BuildPreset, ExportTarget, FrameGenMode, LightingTier, QualityMode,
};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

#[cfg(feature = "gpui")]
use gpui::{Context, Div, Stateful};
#[cfg(feature = "gpui")]
use crate::shell::EditorView;

fn target_label(target: ExportTarget) -> &'static str {
    match target {
        ExportTarget::Exe => "Windows .EXE",
        ExportTarget::Deb => "Linux .deb",
        ExportTarget::AppImage => "Linux AppImage",
        ExportTarget::Apk => "Android .APK",
        ExportTarget::Html => "HTML (WASM)",
    }
}

fn cycle_target(target: ExportTarget) -> ExportTarget {
    match target {
        ExportTarget::Exe => ExportTarget::Deb,
        ExportTarget::Deb => ExportTarget::AppImage,
        ExportTarget::AppImage => ExportTarget::Apk,
        ExportTarget::Apk => ExportTarget::Html,
        ExportTarget::Html => ExportTarget::Exe,
    }
}

fn quality_label(quality: QualityMode) -> &'static str {
    match quality {
        QualityMode::Low => "Low",
        QualityMode::Balanced => "Balanced",
        QualityMode::Ultra => "Ultra",
    }
}

fn cycle_quality(quality: QualityMode) -> QualityMode {
    match quality {
        QualityMode::Low => QualityMode::Balanced,
        QualityMode::Balanced => QualityMode::Ultra,
        QualityMode::Ultra => QualityMode::Low,
    }
}

fn lighting_label(tier: LightingTier) -> &'static str {
    match tier {
        LightingTier::Raster => "Raster PBR",
        LightingTier::RtShadowsReflections => "RT shadows + reflections",
        LightingTier::RtGlobalIllumination => "RT global illumination",
        LightingTier::FullPathTracing => "Full path tracing",
    }
}

fn cycle_lighting(tier: LightingTier) -> LightingTier {
    match tier {
        LightingTier::Raster => LightingTier::RtShadowsReflections,
        LightingTier::RtShadowsReflections => LightingTier::RtGlobalIllumination,
        LightingTier::RtGlobalIllumination => LightingTier::FullPathTracing,
        LightingTier::FullPathTracing => LightingTier::Raster,
    }
}

fn frame_gen_label(mode: FrameGenMode) -> &'static str {
    match mode {
        FrameGenMode::Off => "Off",
        FrameGenMode::Fsr => "FSR",
        FrameGenMode::Dlss => "DLSS",
        FrameGenMode::Auto => "Auto",
    }
}

fn cycle_frame_gen(mode: FrameGenMode) -> FrameGenMode {
    match mode {
        FrameGenMode::Off => FrameGenMode::Fsr,
        FrameGenMode::Fsr => FrameGenMode::Dlss,
        FrameGenMode::Dlss => FrameGenMode::Auto,
        FrameGenMode::Auto => FrameGenMode::Off,
    }
}

#[derive(Debug)]
struct Inner {
    target: ExportTarget,
    /// Explicit override, if the user changed any preset value.
    /// `None` = pure auto-apply for the target.
    override_preset: Option<BuildPreset>,
    output_dir: PathBuf,
    status: String,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            target: ExportTarget::Exe,
            override_preset: None,
            output_dir: PathBuf::from("export"),
            status: "Target: Windows .EXE → Desktop Ultra (auto-applied).".into(),
        }
    }
}

/// The Build-presets panel's state. The shell owns one of these
/// inside [`crate::state::EditorState`] (`build_presets_panel`).
#[derive(Debug, Clone, Default)]
pub struct BuildPresetsPanelState {
    inner: Rc<RefCell<Inner>>,
}

impl BuildPresetsPanelState {
    pub fn new() -> Self {
        Self::default()
    }

    /// The resolved preset for the current target + overrides
    /// (the same value `apply()` returns — an explicit override
    /// always wins over auto-apply).
    pub fn resolved_preset(&self) -> BuildPreset {
        let inner = self.inner.borrow();
        apply(inner.target, inner.override_preset.clone())
    }

    /// The auto-applied preset for the current target (ignoring
    /// overrides).
    pub fn auto_preset(&self) -> BuildPreset {
        preset_for_target(self.inner.borrow().target)
    }

    /// Is an override active?
    pub fn has_override(&self) -> bool {
        self.inner.borrow().override_preset.is_some()
    }

    /// Status line (last action / error).
    pub fn status_line(&self) -> String {
        self.inner.borrow().status.clone()
    }

    /// Folder `preset.json` is written into.
    pub fn set_output_dir(&self, dir: impl Into<PathBuf>) {
        self.inner.borrow_mut().output_dir = dir.into();
    }

    /// Write the resolved preset as `preset.json` into the
    /// panel's output folder — the same file
    /// `packaging/common.sh` `resolve_preset` produces (same
    /// struct, same pretty JSON). Returns the written path.
    pub fn write_preset_json(&self) -> Result<PathBuf, String> {
        let (dir, preset) = {
            let inner = self.inner.borrow();
            (
                inner.output_dir.clone(),
                apply(inner.target, inner.override_preset.clone()),
            )
        };
        let json = serde_json::to_string_pretty(&preset).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let path = dir.join("preset.json");
        std::fs::write(&path, &json).map_err(|e| e.to_string())?;
        self.inner.borrow_mut().status = format!(
            "Wrote preset '{}' → {}.",
            preset.name,
            path.display()
        );
        Ok(path)
    }

    /// Write `preset.json` into an explicit folder (the export
    /// flow's `$OUT`).
    pub fn write_preset_json_to(&self, dir: &Path) -> Result<PathBuf, String> {
        self.set_output_dir(dir);
        self.write_preset_json()
    }

    fn ensure_override(&self) -> BuildPreset {
        let mut inner = self.inner.borrow_mut();
        if inner.override_preset.is_none() {
            inner.override_preset = Some(preset_for_target(inner.target));
        }
        inner.override_preset.clone().unwrap()
    }

    fn set_override(&self, preset: BuildPreset) {
        self.inner.borrow_mut().override_preset = Some(preset);
    }
}

impl Panel for BuildPresetsPanelState {
    fn title(&self) -> String {
        "Build presets — per-platform export".into()
    }

    fn rows(&self) -> Vec<PanelRow> {
        let inner = self.inner.borrow();
        let preset = apply(inner.target, inner.override_preset.clone());
        let mut rows = vec![
            PanelRow::Text(inner.status.clone()),
            PanelRow::Dropdown {
                id: "target".into(),
                label: "Export target".into(),
                current: target_label(inner.target).into(),
            },
            PanelRow::Text(format!(
                "Preset: {} ({}).",
                preset.name,
                if inner.override_preset.is_some() {
                    "override — your changes win over auto-apply"
                } else {
                    "auto-applied for this target"
                }
            )),
            PanelRow::Text(format!(
                "  Quality: {} · Lighting: {} · Frame gen: {}",
                quality_label(preset.quality),
                lighting_label(preset.lighting_tier),
                frame_gen_label(preset.frame_gen_mode)
            )),
            PanelRow::Text(format!(
                "  Shadows: {}px · Texture budget: {} MB · Target: {} fps",
                preset.shadow_resolution_px, preset.texture_budget_mb, preset.target_fps
            )),
        ];
        rows.push(PanelRow::Dropdown {
            id: "quality".into(),
            label: "Quality (override)".into(),
            current: quality_label(preset.quality).into(),
        });
        rows.push(PanelRow::Dropdown {
            id: "lighting".into(),
            label: "Lighting tier (override)".into(),
            current: lighting_label(preset.lighting_tier).into(),
        });
        rows.push(PanelRow::Dropdown {
            id: "frame-gen".into(),
            label: "Frame gen (override)".into(),
            current: frame_gen_label(preset.frame_gen_mode).into(),
        });
        rows.push(PanelRow::Button {
            id: "clear-override".into(),
            label: "Clear overrides (back to auto-apply)".into(),
        });
        rows.push(PanelRow::Text(format!(
            "preset.json goes to: {}/preset.json",
            inner.output_dir.display()
        )));
        rows.push(PanelRow::Button {
            id: "write-preset".into(),
            label: "Write preset.json".into(),
        });
        rows
    }

    fn apply(&self, action: PanelAction) {
        match action {
            PanelAction::Cycle(id) => match id.as_str() {
                "target" => {
                    let mut inner = self.inner.borrow_mut();
                    inner.target = cycle_target(inner.target);
                    // A target change resets overrides: the new
                    // target's auto-applied preset is the base.
                    inner.override_preset = None;
                    inner.status = format!(
                        "Target: {} → {} (auto-applied).",
                        target_label(inner.target),
                        preset_for_target(inner.target).name
                    );
                }
                "quality" => {
                    let mut preset = self.ensure_override();
                    preset.quality = cycle_quality(preset.quality);
                    self.set_override(preset);
                }
                "lighting" => {
                    let mut preset = self.ensure_override();
                    preset.lighting_tier = cycle_lighting(preset.lighting_tier);
                    self.set_override(preset);
                }
                "frame-gen" => {
                    let mut preset = self.ensure_override();
                    preset.frame_gen_mode = cycle_frame_gen(preset.frame_gen_mode);
                    self.set_override(preset);
                }
                _ => {}
            },
            PanelAction::Press(id) => match id.as_str() {
                "clear-override" => {
                    let mut inner = self.inner.borrow_mut();
                    inner.override_preset = None;
                    inner.status = format!(
                        "Overrides cleared — {} auto-applied.",
                        preset_for_target(inner.target).name
                    );
                }
                "write-preset" => {
                    if let Err(e) = self.write_preset_json() {
                        self.inner.borrow_mut().status =
                            format!("Could not write preset.json: {e}");
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
}

/// Render the Build-presets panel (GPUI desktop shell). See the
/// module docs for the shell insertion lines.
#[cfg(feature = "gpui")]
pub fn render_build_presets_panel(
    cx: &mut Context<EditorView>,
    panel: &BuildPresetsPanelState,
) -> Stateful<Div> {
    render_panel(cx, "build-presets", panel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir() -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        std::env::temp_dir().join(format!("build-presets-panel-{n}-{}", std::process::id()))
    }

    #[test]
    fn target_dropdown_auto_applies_the_right_preset() {
        let panel = BuildPresetsPanelState::new();
        assert_eq!(panel.resolved_preset().name, "Desktop Ultra");
        panel.apply(PanelAction::Cycle("target".into())); // deb
        assert_eq!(panel.resolved_preset().name, "Desktop Ultra");
        panel.apply(PanelAction::Cycle("target".into())); // appimage
        assert_eq!(panel.resolved_preset().name, "Desktop Ultra");
        panel.apply(PanelAction::Cycle("target".into())); // apk
        assert_eq!(panel.resolved_preset().name, "Mobile Low");
        assert_eq!(panel.resolved_preset().target_fps, 30);
        panel.apply(PanelAction::Cycle("target".into())); // html
        assert_eq!(panel.resolved_preset().name, "Web Balanced");
        assert_eq!(
            panel.resolved_preset().lighting_tier,
            LightingTier::RtShadowsReflections
        );
    }

    #[test]
    fn override_dropdowns_win_over_auto_apply() {
        let panel = BuildPresetsPanelState::new();
        panel.apply(PanelAction::Cycle("target".into()));
        panel.apply(PanelAction::Cycle("target".into()));
        panel.apply(PanelAction::Cycle("target".into())); // apk → Mobile Low
        assert_eq!(panel.resolved_preset().quality, QualityMode::Low);
        panel.apply(PanelAction::Cycle("quality".into()));
        assert!(panel.has_override());
        assert_eq!(panel.resolved_preset().quality, QualityMode::Balanced);
        assert_eq!(panel.resolved_preset().name, "Mobile Low", "override keeps the base preset");
        panel.apply(PanelAction::Press("clear-override".into()));
        assert!(!panel.has_override());
        assert_eq!(panel.resolved_preset().quality, QualityMode::Low);
    }

    #[test]
    fn write_preset_json_matches_the_packaging_seam() {
        let dir = temp_dir();
        let panel = BuildPresetsPanelState::new();
        panel.set_output_dir(dir.join("out"));
        // apk → Mobile Low, with a lighting override.
        panel.apply(PanelAction::Cycle("target".into()));
        panel.apply(PanelAction::Cycle("target".into()));
        panel.apply(PanelAction::Cycle("target".into()));
        panel.apply(PanelAction::Cycle("lighting".into()));
        let path = panel.write_preset_json().expect("write works");
        assert_eq!(path, dir.join("out").join("preset.json"));
        let text = fs::read_to_string(&path).unwrap();
        // The keys packaging/common.sh reads must be there.
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(json["name"], "Mobile Low");
        assert_eq!(json["target_fps"], 30);
        assert_eq!(json["lighting_tier"], "ray_traced_shadows_reflections");
        assert_eq!(json["target"], "apk");
        // And the file round-trips to the exact resolved preset —
        // the same struct the preset_json example prints.
        let back: BuildPreset = serde_json::from_str(&text).unwrap();
        assert_eq!(back, panel.resolved_preset());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn preset_rows_show_the_full_summary() {
        let panel = BuildPresetsPanelState::new();
        let rows = panel.rows();
        assert!(rows.iter().any(|r| matches!(r, PanelRow::Text(t) if t.contains("Desktop Ultra"))));
        assert!(rows.iter().any(|r| matches!(r, PanelRow::Text(t) if t.contains("4096px") && t.contains("4096 MB") && t.contains("60 fps"))));
    }
}
