//! VR/XR panel state for the editor (Round 4, item 36).
//!
//! The VR panel is the editor UI for VR/XR (see the `vr-xr`
//! crate): a mode dropdown (Off / Mock preview / Headset), an
//! enable checkbox, and an IPD value. This module is
//! framework-free state, like the rest of the editor: the GPUI
//! shell (desktop) and the wgpu UI (Android) render it; the
//! state machine here is what tests prove.
//!
//! The panel owns no session and no runtime: `refresh_runtime`
//! records the probe result for display, `to_config` builds the
//! validated [`vr_xr::session::VrConfig`] the shell hands to a
//! real [`vr_xr::session::VrSession`], and the shell reports
//! session lifecycle back through `note_started` /
//! `note_stopped` / `note_error`.
//!
//! VR is OFF by default and stays off until the user both picks
//! a mode and ticks the checkbox. Mock preview uses the
//! scripted-poses backend — it proves the panel, the session
//! state machine and the scene wiring with no headset; it never
//! claims a headset works.
//!
//! Dropdowns/checkboxes only, like every other panel — no node
//! graph anywhere.

use vr_xr::runtime::RuntimeInfo;
use vr_xr::session::{BackendChoice, VrConfig};
use vr_xr::{ReferenceSpace, DEFAULT_FAR_M, DEFAULT_IPD_M, DEFAULT_NEAR_M};

/// The panel's mode dropdown value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VrMode {
    /// VR off (default). Editing and Play are untouched.
    #[default]
    Off,
    /// Scripted poses, no headset — proves the pipeline.
    MockPreview,
    /// A real headset through the OpenXR runtime.
    Headset,
}

impl VrMode {
    /// Dropdown label shown in the panel.
    pub fn label(self) -> &'static str {
        match self {
            VrMode::Off => "Off",
            VrMode::MockPreview => "Mock preview (no headset)",
            VrMode::Headset => "Headset (OpenXR)",
        }
    }

    /// Backend the mode selects. `Off` has no backend — the
    /// session is never started in that mode.
    pub fn backend(self) -> Option<BackendChoice> {
        match self {
            VrMode::Off => None,
            VrMode::MockPreview => Some(BackendChoice::Mock),
            VrMode::Headset => Some(BackendChoice::Auto),
        }
    }
}

/// The VR panel's state. The shell owns one of these inside
/// [`crate::state::EditorState`] (`vr_panel`).
#[derive(Debug, Clone)]
pub struct VrPanelState {
    /// Mode dropdown value (default Off).
    pub mode: VrMode,
    /// Master enable checkbox (default false). VR starts only
    /// when the mode is not Off AND this is on.
    pub enabled: bool,
    /// Eye separation in metres (default 0.063, clamped
    /// 0.050–0.080 on set).
    pub ipd_m: f32,
    /// Near clip plane in metres (default 0.05).
    pub near_m: f32,
    /// Far clip plane in metres (default 1000).
    pub far_m: f32,
    /// Reference space dropdown (default Local).
    pub reference_space: ReferenceSpace,
    /// Last runtime probe, if the shell has run one.
    pub runtime: Option<RuntimeInfo>,
    /// Last status message for the status line.
    pub status: String,
    /// True once the shell reports a live session behind this panel.
    pub live: bool,
    /// Frames produced by the live session, as last reported.
    pub frames_produced: u64,
    /// Frames whose head tracking was lost, as last reported.
    pub frames_tracking_lost: u64,
}

impl Default for VrPanelState {
    fn default() -> Self {
        Self {
            mode: VrMode::Off,
            enabled: false,
            ipd_m: DEFAULT_IPD_M,
            near_m: DEFAULT_NEAR_M,
            far_m: DEFAULT_FAR_M,
            reference_space: ReferenceSpace::Local,
            runtime: None,
            status: "VR is off.".to_string(),
            live: false,
            frames_produced: 0,
            frames_tracking_lost: 0,
        }
    }
}

impl VrPanelState {
    pub fn new() -> Self {
        Self::default()
    }

    /// True when a session may start: a mode is picked AND the
    /// checkbox is on. Either alone enables nothing.
    pub fn can_start(&self) -> bool {
        self.mode != VrMode::Off && self.enabled
    }

    /// Set the mode from the dropdown. Switching to Off stops
    /// nothing by itself (the shell stops the live session), but
    /// the panel records that VR is off.
    pub fn set_mode(&mut self, mode: VrMode) {
        self.mode = mode;
        self.status = match mode {
            VrMode::Off => "VR is off.".to_string(),
            VrMode::MockPreview => {
                "Mock preview selected — scripted poses, no headset.".to_string()
            }
            VrMode::Headset => match &self.runtime {
                Some(info) if info.available => format!(
                    "Headset selected. {} (IPD is hardware-owned in Headset mode — the IPD value below applies to Mock preview only.)",
                    info.status_line()
                ),
                Some(info) => format!(
                    "Headset selected. {} (IPD is hardware-owned in Headset mode — the IPD value below applies to Mock preview only.)",
                    info.status_line()
                ),
                None => "Headset selected — runtime not probed yet. (IPD is hardware-owned in Headset mode — the IPD value below applies to Mock preview only.)"
                    .to_string(),
            },
        };
    }

    /// The enable checkbox. Turning it off never starts
    /// anything; turning it on starts nothing either — the shell
    /// starts the session from the panel's Start action.
    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        if !on {
            self.status = "VR is off (disabled).".to_string();
        }
    }

    /// Set the IPD in metres, clamped to 50–80 mm.
    ///
    /// Honest scope: this value drives Mock preview (and the
    /// `stereo_views` math). In Headset mode the headset owns
    /// the IPD — the runtime-located eye poses already encode
    /// the physical eye separation, and this slider changes
    /// nothing on a real headset. The panel says so in the
    /// Headset status line (see `set_mode`).
    pub fn set_ipd_m(&mut self, ipd_m: f32) {
        self.ipd_m = if ipd_m.is_finite() {
            ipd_m.clamp(0.050, 0.080)
        } else {
            DEFAULT_IPD_M
        };
    }

    /// Record a runtime probe result for display. A missing
    /// runtime is a normal display state, never an error popup.
    pub fn refresh_runtime(&mut self, info: RuntimeInfo) {
        self.status = info.status_line();
        self.runtime = Some(info);
    }

    /// One line for the panel header / status bar.
    pub fn status_line(&self) -> String {
        if self.live {
            format!(
                "VR live ({}): {} frames, {} tracking-lost",
                self.mode.label(),
                self.frames_produced,
                self.frames_tracking_lost
            )
        } else if !self.can_start() {
            self.status.clone()
        } else {
            format!(
                "VR ready to start ({}) — {}",
                self.mode.label(),
                self.status
            )
        }
    }

    /// Build the session config from the panel. Refused when
    /// the panel cannot start (mode Off or checkbox off) — the
    /// shell must not build a session from a panel that says no.
    pub fn to_config(&self) -> Result<VrConfig, String> {
        let Some(backend) = self.mode.backend() else {
            return Err("VR mode is Off — pick Mock preview or Headset first".to_string());
        };
        if !self.enabled {
            return Err("VR is not enabled — tick the enable checkbox first".to_string());
        }
        let mut config = VrConfig {
            enabled: true,
            backend,
            ipd_m: self.ipd_m,
            near_m: self.near_m,
            far_m: self.far_m,
            reference_space: self.reference_space,
            render_scale: 1.0,
        };
        config.validate().map_err(|e| e.to_string())?;
        Ok(config)
    }

    /// The shell reports a live session behind this panel.
    pub fn note_started(&mut self, runtime_name: &str) {
        self.live = true;
        self.status = format!("VR session running ({})", runtime_name);
    }

    /// The shell reports the session ended (frames as counted
    /// by the session).
    pub fn note_stopped(&mut self, frames_produced: u64, frames_tracking_lost: u64) {
        self.live = false;
        self.frames_produced = frames_produced;
        self.frames_tracking_lost = frames_tracking_lost;
        self.status = format!("VR session ended after {} frames", frames_produced);
    }

    /// The shell reports a session failure. The panel records
    /// it verbatim and goes back to not-live.
    pub fn note_error(&mut self, message: impl Into<String>) {
        self.live = false;
        self.status = message.into();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_defaults_are_off() {
        let panel = VrPanelState::default();
        assert_eq!(panel.mode, VrMode::Off);
        assert!(!panel.enabled);
        assert!(!panel.can_start());
        assert!(panel.to_config().is_err());
        assert!(!panel.live);
    }

    #[test]
    fn mode_alone_and_checkbox_alone_each_enable_nothing() {
        let mut panel = VrPanelState::default();
        panel.set_mode(VrMode::MockPreview);
        assert!(
            !panel.can_start(),
            "mode without the checkbox enables nothing"
        );
        assert!(panel.to_config().is_err());

        let mut panel2 = VrPanelState::default();
        panel2.set_enabled(true);
        assert!(
            !panel2.can_start(),
            "checkbox without a mode enables nothing"
        );
        assert!(panel2.to_config().is_err());
    }

    #[test]
    fn both_on_builds_a_mock_config() {
        let mut panel = VrPanelState::default();
        panel.set_mode(VrMode::MockPreview);
        panel.set_enabled(true);
        assert!(panel.can_start());
        let config = panel.to_config().unwrap();
        assert!(config.enabled);
        assert_eq!(config.backend, BackendChoice::Mock);
        assert!((config.ipd_m - 0.063).abs() < 1e-6);
    }

    #[test]
    fn headset_mode_selects_the_real_backend() {
        let mut panel = VrPanelState::default();
        panel.set_mode(VrMode::Headset);
        panel.set_enabled(true);
        let config = panel.to_config().unwrap();
        assert_eq!(config.backend, BackendChoice::Auto);
    }

    #[test]
    fn ipd_is_clamped() {
        let mut panel = VrPanelState::default();
        panel.set_ipd_m(0.5);
        assert!((panel.ipd_m - 0.080).abs() < 1e-6);
        panel.set_ipd_m(0.001);
        assert!((panel.ipd_m - 0.050).abs() < 1e-6);
        panel.set_ipd_m(f32::NAN);
        assert!((panel.ipd_m - DEFAULT_IPD_M).abs() < 1e-6);
    }

    #[test]
    fn runtime_refresh_shows_unavailable_honestly() {
        let mut panel = VrPanelState::default();
        panel.set_mode(VrMode::Headset);
        panel.refresh_runtime(RuntimeInfo::unavailable("no runtime here"));
        assert!(panel.status.contains("No XR runtime"));
        assert!(!panel.live);
        // The panel still builds a config — the session start is
        // what refuses, with the runtime's reason.
        panel.set_enabled(true);
        assert!(panel.to_config().is_ok());
    }

    #[test]
    fn lifecycle_notes_track_live_state() {
        let mut panel = VrPanelState::default();
        panel.set_mode(VrMode::MockPreview);
        panel.set_enabled(true);
        panel.note_started("Mock (scripted poses, no headset)");
        assert!(panel.live);
        assert!(panel.status_line().contains("VR live"));
        panel.note_stopped(120, 2);
        assert!(!panel.live);
        assert_eq!(panel.frames_produced, 120);
        assert_eq!(panel.frames_tracking_lost, 2);
        panel.note_error("session failed: boom");
        assert!(panel.status.contains("boom"));
    }
}
