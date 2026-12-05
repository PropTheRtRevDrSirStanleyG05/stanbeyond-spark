//! XR runtimes: what the engine found, one stereo frame of
//! tracking data, and the backend seam.
//!
//! [`XrRuntimeBackend`] is the only trait the session talks to.
//! Three implementations ship:
//!
//! - [`NullRuntime`] — no runtime; probe reports unavailable.
//! - [`MockRuntime`] — scripted deterministic poses; the only
//!   backend that can produce frames with no runtime at all.
//! - [`crate::openxr_backend::OpenXrRuntime`] (feature `openxr`)
//!   — the real OpenXR binding.

use crate::pose::Pose;
use crate::session::VrConfig;
use crate::views::{Fov, StereoViews};
use crate::{ReferenceSpace, VrError, DEFAULT_FAR_M, DEFAULT_IPD_M, DEFAULT_NEAR_M};

/// What a runtime probe found. `available == false` is a normal,
/// expected state on a machine with no headset — the editor shows
/// `status_line()` and VR stays off, nothing crashes.
#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeInfo {
    pub available: bool,
    /// Runtime name as reported by the loader, e.g. "Monado",
    /// "SteamVR", or "none" when unavailable.
    pub name: String,
    /// Runtime version string, "" when unknown/unavailable.
    pub version: String,
    /// Human-readable reason when unavailable (or a caveat when
    /// available, e.g. "headless — no HMD connected").
    pub reason: Option<String>,
    /// Recommended per-eye render size, if the runtime reported
    /// one (0, 0 = unknown).
    pub recommended_view_size: (u32, u32),
    /// Horizontal FOV in degrees, if known. `None` = unknown:
    /// the probe cannot read it (the runtime only reports FOV
    /// on located views, i.e. once a session is running — the
    /// real backend fills this in from the first located frame).
    /// Never report 0.0 for "unknown": 0 is a plausible-looking
    /// number and reads as a broken headset.
    pub horizontal_fov_deg: Option<f32>,
}

impl RuntimeInfo {
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            available: false,
            name: "none".to_string(),
            version: String::new(),
            reason: Some(reason.into()),
            recommended_view_size: (0, 0),
            horizontal_fov_deg: None,
        }
    }

    /// One line for the editor status bar / VR panel.
    pub fn status_line(&self) -> String {
        match (self.available, &self.reason) {
            (true, None) => format!("XR runtime: {} {}", self.name, self.version),
            (true, Some(note)) => format!("XR runtime: {} {} ({})", self.name, self.version, note),
            (false, Some(reason)) => format!("No XR runtime: {}", reason),
            (false, None) => "No XR runtime detected".to_string(),
        }
    }
}

/// How good the tracking data in a frame is. A `Limited` or
/// `Lost` head pose must never move the camera — the session
/// keeps the last valid pose instead (see
/// [`crate::session::VrSession::poll_frame`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackingState {
    Valid,
    Limited,
    Lost,
}

/// Which hand a controller is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Hand {
    Left,
    Right,
}

/// One controller's state for one frame: pose + inputs.
/// Analogue values are 0.0–1.0; `buttons` is a bitmask whose
/// bits are the OpenXR standard button paths (trigger, squeeze,
/// thumbstick click, A/B/X/Y, menu) in that order — see
/// [`ControllerState::BUTTON_NAMES`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ControllerState {
    pub hand: Hand,
    pub pose: Pose,
    pub tracking: TrackingState,
    pub trigger: f32,
    pub grip: f32,
    pub thumbstick: [f32; 2],
    pub buttons: u32,
}

impl ControllerState {
    pub const BUTTON_NAMES: [&'static str; 8] = [
        "trigger",
        "squeeze",
        "thumbstick_click",
        "button_a_x",
        "button_b_y",
        "menu",
        "system",
        "thumbrest_touch",
    ];

    pub fn button_pressed(&self, index: usize) -> bool {
        index < 32 && (self.buttons >> index) & 1 == 1
    }

    pub fn button_name(index: usize) -> Option<&'static str> {
        Self::BUTTON_NAMES.get(index).copied()
    }
}

/// One rendered stereo frame's worth of tracking data: the head
/// pose, the two eye views derived from it, both controllers,
/// and the predicted display time the views are valid for.
#[derive(Debug, Clone, PartialEq)]
pub struct StereoFrame {
    pub frame_index: u64,
    /// Predicted display time in nanoseconds (runtime clock).
    pub predicted_display_time_ns: i64,
    /// True when the runtime says this frame should be rendered
    /// (a frame that should not render still carries poses, but
    /// the submitter must not present it).
    pub should_render: bool,
    pub head: Pose,
    pub head_tracking: TrackingState,
    pub views: StereoViews,
    pub controllers: [ControllerState; 2],
}

impl StereoFrame {
    pub fn controller(&self, hand: Hand) -> &ControllerState {
        match hand {
            Hand::Left => &self.controllers[0],
            Hand::Right => &self.controllers[1],
        }
    }
}

/// The backend seam. A backend owns the connection to one XR
/// runtime (or to nothing / to scripted data) and turns it into
/// [`StereoFrame`]s. All methods are synchronous and must never
/// block the editor: `poll_frame` returns `Ok(None)` when no
/// frame is due yet.
pub trait XrRuntimeBackend {
    /// Short name for logs / the panel, e.g. "openxr", "mock".
    fn name(&self) -> &'static str;
    /// Detect the runtime. Cheap and side-effect free: it must
    /// never start a session or show anything.
    fn probe(&self) -> RuntimeInfo;
    /// Start a session (blocking call into the runtime; returns
    /// once the session exists, not once the first frame is due).
    fn begin_session(&mut self, config: &VrConfig) -> Result<(), VrError>;
    /// End the session, if one is running. Idempotent.
    fn end_session(&mut self);
    /// True while a session is running.
    fn is_session_running(&self) -> bool;
    /// Wait for / produce the next frame. `Ok(None)` = no frame
    /// due yet (caller retries next engine tick).
    fn poll_frame(&mut self) -> Result<Option<StereoFrame>, VrError>;

    /// Install the renderer that draws each eye (see
    /// [`crate::openxr_backend::StereoSubmitter`]). This is the
    /// session-level install path: a session built with
    /// [`crate::session::VrSession::new`] has no submitter, and
    /// the renderer installs its own once it owns a device.
    /// Backends with no stereo slot (mock, null) refuse with an
    /// error. Installing while a session is running is refused.
    fn install_submitter(
        &mut self,
        _submitter: Box<dyn crate::openxr_backend::StereoSubmitter>,
    ) -> Result<(), VrError> {
        Err(VrError::OpenXr(
            "this backend has no stereo submitter slot — only the real OpenXR backend accepts one"
                .into(),
        ))
    }

    /// Install the renderer's Vulkan handles (see
    /// [`crate::openxr_backend::VulkanHandles`]). Same install
    /// path as [`Self::install_submitter`]: backends with no
    /// Vulkan session refuse, and installing while a session is
    /// running is refused.
    fn install_vulkan_handles(
        &mut self,
        _handles: crate::openxr_backend::VulkanHandles,
    ) -> Result<(), VrError> {
        Err(VrError::OpenXr(
            "this backend has no Vulkan session to bind handles to — only the real OpenXR backend accepts them"
                .into(),
        ))
    }

    /// Fire a haptic pulse on one controller (amplitude 0.0–1.0,
    /// duration in milliseconds). Backends with no haptic output
    /// (null) refuse; the mock records the request for tests.
    /// A call with no live session is a no-op success on the
    /// real backend (there is nothing to vibrate) — it is not
    /// an error.
    fn trigger_haptic(
        &mut self,
        _hand: Hand,
        _amplitude: f32,
        _duration_ms: u32,
    ) -> Result<(), VrError> {
        Err(VrError::OpenXr("this backend has no haptic output".into()))
    }

    /// The last controller-input error, if the backend had to
    /// degrade input (e.g. an action sync failed and the frame's
    /// controllers came back `Lost`). `None` = no input error
    /// recorded. Backends that never degrade input return `None`.
    fn last_input_error(&self) -> Option<String> {
        None
    }

    /// Interaction profiles the backend successfully bound
    /// controller actions to (e.g. `khr/simple_controller`).
    /// Empty when no action set is installed (mock, null, or a
    /// real backend before `begin_session`).
    fn bound_interaction_profiles(&self) -> Vec<&'static str> {
        Vec::new()
    }

    /// The last runtime session state the backend observed
    /// (`READY`, `FOCUSED`, `VISIBLE`, `STOPPING`,
    /// `LOSS_PENDING`, `EXITING`), if the backend tracks one.
    /// `None` before any session state has been observed.
    fn runtime_session_state(&self) -> Option<&'static str> {
        None
    }
}

/// No runtime at all: probe always reports unavailable, and a
/// session start always fails with a reason instead of hanging.
#[derive(Debug, Default)]
pub struct NullRuntime;

impl XrRuntimeBackend for NullRuntime {
    fn name(&self) -> &'static str {
        "none"
    }

    fn probe(&self) -> RuntimeInfo {
        RuntimeInfo::unavailable(
            "no OpenXR runtime found (no XR_RUNTIME_JSON and no system loader manifest) — install a runtime such as Monado or SteamVR, or use Mock preview",
        )
    }

    fn begin_session(&mut self, _config: &VrConfig) -> Result<(), VrError> {
        Err(VrError::RuntimeUnavailable(
            "no OpenXR runtime found (no XR_RUNTIME_JSON and no system loader manifest) — install a runtime such as Monado or SteamVR, or use Mock preview".to_string(),
        ))
    }

    fn end_session(&mut self) {}

    fn is_session_running(&self) -> bool {
        false
    }

    fn poll_frame(&mut self) -> Result<Option<StereoFrame>, VrError> {
        Err(VrError::NotRunning)
    }
}

/// Scripted deterministic poses — the only backend that works
/// with no runtime. Used by the crate tests, by the editor's
/// Mock-preview mode, and by the headless stereo-frame proof
/// (see `README.md`). NEVER chosen implicitly: the session only
/// builds it for the explicit `BackendChoice::Mock`.
///
/// The head drifts on a slow circle at standing eye height
/// (1.6 m) and yaws to follow it, so successive frames have
/// visibly different poses; the controllers hover in front of
/// the head at fixed offsets, with the trigger values sweeping
/// so input flow is observable too.
///
/// The mock honours the session config, like the real backend:
/// `render_scale` scales the view size (base 1024×1024, min
/// 64 px), and `reference_space` changes the head-pose origin
/// the way the OpenXR spaces do — `Stage` reports poses
/// relative to the floor (head starts at standing eye height,
/// 1.6 m), `Local` reports poses relative to the session-start
/// head pose (head starts at the origin and drifts from there).
/// `ipd_m` sets the eye separation, as before.
#[derive(Debug)]
pub struct MockRuntime {
    running: bool,
    frame_index: u64,
    head_pose: Pose,
    ipd_m: f32,
    fov: Fov,
    view_size: (u32, u32),
    render_scale: f32,
    reference_space: ReferenceSpace,
    /// Last haptic request (`trigger_haptic`), for tests.
    last_haptic: Option<(Hand, f32, u32)>,
}

impl Default for MockRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl MockRuntime {
    pub fn new() -> Self {
        Self {
            running: false,
            frame_index: 0,
            head_pose: Pose::from_position_euler([0.0, 1.6, 0.15], 0.0, 0.0, 0.0),
            ipd_m: DEFAULT_IPD_M,
            fov: Fov::symmetric(0.8),
            view_size: (1024, 1024),
            render_scale: 1.0,
            reference_space: ReferenceSpace::Local,
            last_haptic: None,
        }
    }

    /// Last haptic request recorded via `trigger_haptic`
    /// (`(hand, amplitude, duration_ms)`), if any.
    pub fn last_haptic(&self) -> Option<(Hand, f32, u32)> {
        self.last_haptic
    }

    /// Fix the head pose (tests / scripted demos). The drift
    /// resumes from this pose on the next frame.
    pub fn set_head_pose(&mut self, pose: Pose) {
        self.head_pose = pose.normalized();
    }

    /// Fix the FOV the mock reports (default: symmetric ~91.7°).
    pub fn set_fov(&mut self, fov: Fov) {
        self.fov = fov;
    }

    fn frame_for(&self, index: u64) -> StereoFrame {
        // t advances 20 ms per frame: a full head circle takes
        // ~31 s, slow enough to watch, fast enough to see move.
        let t = index as f32 * 0.02;
        let yaw = t * 0.2;
        let drift = Pose::from_position_euler(
            [0.15 * (t * 0.2).sin(), 0.0, 0.15 * ((t * 0.2).cos() - 1.0)],
            0.0,
            yaw,
            0.0,
        );
        let head = match self.reference_space {
            ReferenceSpace::Stage => self.head_pose.compose(&drift),
            ReferenceSpace::Local => {
                // Origin at the session-start head pose: the
                // head starts at the origin (same orientation)
                // and drifts from there.
                Pose::new([0.0, 0.0, 0.0], self.head_pose.orientation).compose(&drift)
            }
        };
        // Controllers: fixed offsets in head space, so they move
        // with the head — like hands held in front of the chest.
        let mk_controller = |hand: Hand, side: f32| {
            // Pure translation in head space (identity rotation):
            // the hands keep the head's orientation, they do not
            // double it.
            let offset = Pose::new([side * 0.25, -0.18, -0.45], [0.0, 0.0, 0.0, 1.0]);
            let pose = head.compose(&offset);
            ControllerState {
                hand,
                pose,
                tracking: TrackingState::Valid,
                trigger: 0.5 + 0.5 * (t * 0.7 + side).sin(),
                grip: 0.5 + 0.5 * (t * 0.5).cos(),
                thumbstick: [0.3 * (t * 0.3).sin(), 0.3 * (t * 0.4).cos()],
                buttons: if (index / 30) % 2 == 0 { 1 << 0 } else { 0 },
            }
        };
        let views = crate::views::stereo_views(&head, self.ipd_m, self.fov, self.view_size);
        StereoFrame {
            frame_index: index,
            predicted_display_time_ns: index as i64 * 20_000_000,
            should_render: true,
            head,
            head_tracking: TrackingState::Valid,
            views,
            controllers: [
                mk_controller(Hand::Left, -1.0),
                mk_controller(Hand::Right, 1.0),
            ],
        }
    }
}

impl XrRuntimeBackend for MockRuntime {
    fn name(&self) -> &'static str {
        "mock"
    }

    fn probe(&self) -> RuntimeInfo {
        RuntimeInfo {
            available: true,
            name: "Mock (scripted poses, no headset)".to_string(),
            version: "0.1.0".to_string(),
            reason: Some(
                "no real runtime — scripted poses only, never claim headset parity".to_string(),
            ),
            recommended_view_size: self.view_size,
            horizontal_fov_deg: Some(self.fov.horizontal_deg()),
        }
    }

    fn begin_session(&mut self, config: &VrConfig) -> Result<(), VrError> {
        self.running = true;
        self.frame_index = 0;
        self.ipd_m = config.ipd_m;
        self.render_scale = config.render_scale;
        self.reference_space = config.reference_space;
        // Render scale scales the base 1024×1024 view, like the
        // real backend scales the runtime-recommended size.
        let scaled = ((1024.0 * config.render_scale) as u32).max(64);
        self.view_size = (scaled, scaled);
        Ok(())
    }

    fn end_session(&mut self) {
        self.running = false;
    }

    fn is_session_running(&self) -> bool {
        self.running
    }

    fn poll_frame(&mut self) -> Result<Option<StereoFrame>, VrError> {
        if !self.running {
            return Err(VrError::NotRunning);
        }
        let frame = self.frame_for(self.frame_index);
        self.frame_index += 1;
        Ok(Some(frame))
    }

    fn trigger_haptic(
        &mut self,
        hand: Hand,
        amplitude: f32,
        duration_ms: u32,
    ) -> Result<(), VrError> {
        // No hardware to vibrate — record the request so tests
        // and Mock preview can observe it.
        self.last_haptic = Some((hand, amplitude.clamp(0.0, 1.0), duration_ms));
        Ok(())
    }
}

/// The near/far planes a backend reports for its views. Kept
/// here so the mock and the OpenXR backend agree on defaults.
pub fn default_clip_planes() -> (f32, f32) {
    (DEFAULT_NEAR_M, DEFAULT_FAR_M)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn null_runtime_is_unavailable_and_refuses_sessions() {
        let mut null = NullRuntime;
        let info = null.probe();
        assert!(!info.available);
        assert!(info.status_line().starts_with("No XR runtime"));
        assert!(matches!(
            null.begin_session(&VrConfig::default()),
            Err(VrError::RuntimeUnavailable(_))
        ));
        assert!(!null.is_session_running());
        assert!(matches!(null.poll_frame(), Err(VrError::NotRunning)));
    }

    #[test]
    fn mock_runtime_frames_advance_and_eyes_stay_ipd_apart() {
        let mut mock = MockRuntime::new();
        assert!(mock.probe().available);
        mock.begin_session(&VrConfig::default()).unwrap();
        let f0 = mock.poll_frame().unwrap().unwrap();
        let f1 = mock.poll_frame().unwrap().unwrap();
        assert_eq!(f0.frame_index, 0);
        assert_eq!(f1.frame_index, 1);
        assert!(f1.predicted_display_time_ns > f0.predicted_display_time_ns);
        // Head moved between frames; eyes stay IPD apart.
        assert_ne!(f0.head.position, f1.head.position);
        for f in [f0, f1] {
            let dx = f.views.right.pose.position[0] - f.views.left.pose.position[0];
            let dy = f.views.right.pose.position[1] - f.views.left.pose.position[1];
            let dz = f.views.right.pose.position[2] - f.views.left.pose.position[2];
            let dist = (dx * dx + dy * dy + dz * dz).sqrt();
            assert!((dist - DEFAULT_IPD_M).abs() < 1e-6, "eye distance {dist}");
            assert_eq!(f.head_tracking, TrackingState::Valid);
            assert_eq!(f.controller(Hand::Left).hand, Hand::Left);
            assert_eq!(f.controller(Hand::Right).hand, Hand::Right);
        }
        mock.end_session();
        assert!(!mock.is_session_running());
        assert!(matches!(mock.poll_frame(), Err(VrError::NotRunning)));
    }

    #[test]
    fn mock_uses_set_head_pose_as_drift_origin_and_configured_ipd() {
        let origin = Pose::from_position_euler([2.0, 1.4, -3.0], 0.0, 0.6, 0.0);
        let mut mock = MockRuntime::new();
        mock.set_head_pose(origin);
        mock.begin_session(&VrConfig {
            ipd_m: 0.074,
            // Stage space: poses are floor-relative, so the
            // set head pose is the drift origin verbatim.
            reference_space: ReferenceSpace::Stage,
            ..VrConfig::default()
        })
        .unwrap();
        let first = mock.poll_frame().unwrap().unwrap();
        let later = mock.poll_frame().unwrap().unwrap();
        assert_eq!(first.head.position, origin.position);
        assert_eq!(first.head.orientation, origin.orientation);
        assert_ne!(later.head.position, first.head.position);
        for frame in [first, later] {
            let dx = frame.views.right.pose.position[0] - frame.views.left.pose.position[0];
            let dy = frame.views.right.pose.position[1] - frame.views.left.pose.position[1];
            let dz = frame.views.right.pose.position[2] - frame.views.left.pose.position[2];
            assert!(((dx * dx + dy * dy + dz * dz).sqrt() - 0.074).abs() < 1e-6);
        }
    }

    #[test]
    fn mock_default_ipd_is_preserved_at_session_start() {
        let mut mock = MockRuntime::new();
        mock.begin_session(&VrConfig::default()).unwrap();
        let frame = mock.poll_frame().unwrap().unwrap();
        let dx = frame.views.right.pose.position[0] - frame.views.left.pose.position[0];
        let dy = frame.views.right.pose.position[1] - frame.views.left.pose.position[1];
        let dz = frame.views.right.pose.position[2] - frame.views.left.pose.position[2];
        assert!(((dx * dx + dy * dy + dz * dz).sqrt() - DEFAULT_IPD_M).abs() < 1e-6);
    }

    #[test]
    fn mock_honours_render_scale_on_view_size() {
        let mut mock = MockRuntime::new();
        mock.begin_session(&VrConfig {
            render_scale: 0.5,
            ..VrConfig::default()
        })
        .unwrap();
        let frame = mock.poll_frame().unwrap().unwrap();
        assert_eq!(frame.views.left.recommended_width, 512);
        assert_eq!(frame.views.left.recommended_height, 512);
        assert_eq!(mock.probe().recommended_view_size, (512, 512));

        let mut mock2 = MockRuntime::new();
        mock2
            .begin_session(&VrConfig {
                render_scale: 2.0,
                ..VrConfig::default()
            })
            .unwrap();
        let frame2 = mock2.poll_frame().unwrap().unwrap();
        assert_eq!(frame2.views.left.recommended_width, 2048);
    }

    #[test]
    fn mock_local_space_starts_at_origin_stage_at_eye_height() {
        // Local (default): origin at the session-start head
        // pose — the head starts at the origin.
        let mut local = MockRuntime::new();
        local.begin_session(&VrConfig::default()).unwrap();
        let first = local.poll_frame().unwrap().unwrap();
        assert!((first.head.position[0]).abs() < 1e-6);
        assert!((first.head.position[1]).abs() < 1e-6);
        assert!((first.head.position[2]).abs() < 1e-6);

        // Stage: floor origin — the head starts at standing
        // eye height (1.6 m).
        let mut stage = MockRuntime::new();
        stage
            .begin_session(&VrConfig {
                reference_space: ReferenceSpace::Stage,
                ..VrConfig::default()
            })
            .unwrap();
        let first = stage.poll_frame().unwrap().unwrap();
        assert!((first.head.position[1] - 1.6).abs() < 1e-6);
        assert!((first.head.position[2] - 0.15).abs() < 1e-6);
    }

    #[test]
    fn mock_records_haptic_requests() {
        let mut mock = MockRuntime::new();
        mock.begin_session(&VrConfig::default()).unwrap();
        assert_eq!(mock.last_haptic(), None);
        mock.trigger_haptic(Hand::Left, 0.7, 120).unwrap();
        assert_eq!(mock.last_haptic(), Some((Hand::Left, 0.7, 120)));
        // Amplitude clamps to 0..=1; the latest request wins.
        mock.trigger_haptic(Hand::Right, 2.5, 30).unwrap();
        assert_eq!(mock.last_haptic(), Some((Hand::Right, 1.0, 30)));
    }

    #[test]
    fn mock_controller_inputs_stay_in_range() {
        let mut mock = MockRuntime::new();
        mock.begin_session(&VrConfig::default()).unwrap();
        for _ in 0..120 {
            let f = mock.poll_frame().unwrap().unwrap();
            for c in f.controllers {
                assert!((0.0..=1.0).contains(&c.trigger));
                assert!((0.0..=1.0).contains(&c.grip));
                assert!(c.thumbstick[0].abs() <= 1.0 && c.thumbstick[1].abs() <= 1.0);
                assert!(c.pose.is_valid());
            }
        }
    }

    #[test]
    fn runtime_info_status_lines() {
        let ok = RuntimeInfo {
            available: true,
            name: "Monado".into(),
            version: "24.1.0".into(),
            reason: None,
            recommended_view_size: (1440, 1600),
            horizontal_fov_deg: Some(100.0),
        };
        assert_eq!(ok.status_line(), "XR runtime: Monado 24.1.0");
        let off = RuntimeInfo::unavailable("no runtime");
        assert_eq!(off.status_line(), "No XR runtime: no runtime");
    }
}
