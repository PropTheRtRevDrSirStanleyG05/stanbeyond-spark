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
use crate::{VrError, DEFAULT_FAR_M, DEFAULT_IPD_M, DEFAULT_NEAR_M};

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
    /// Horizontal FOV in degrees, if known (0 = unknown).
    pub horizontal_fov_deg: f32,
}

impl RuntimeInfo {
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            available: false,
            name: "none".to_string(),
            version: String::new(),
            reason: Some(reason.into()),
            recommended_view_size: (0, 0),
            horizontal_fov_deg: 0.0,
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
#[derive(Debug)]
pub struct MockRuntime {
    running: bool,
    frame_index: u64,
    head_pose: Pose,
    ipd_m: f32,
    fov: Fov,
    view_size: (u32, u32),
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
        }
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
        let head = self.head_pose.compose(&drift);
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
            horizontal_fov_deg: self.fov.horizontal_deg(),
        }
    }

    fn begin_session(&mut self, config: &VrConfig) -> Result<(), VrError> {
        self.running = true;
        self.frame_index = 0;
        self.ipd_m = config.ipd_m;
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
            horizontal_fov_deg: 100.0,
        };
        assert_eq!(ok.status_line(), "XR runtime: Monado 24.1.0");
        let off = RuntimeInfo::unavailable("no runtime");
        assert_eq!(off.status_line(), "No XR runtime: no runtime");
    }
}
