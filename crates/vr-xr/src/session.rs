//! VR session: configuration, lifecycle state machine, and the
//! per-frame pump that moves tracking data into the scene.
//!
//! States: `Idle` → `Running` → `Idle`. There is no half-started
//! state: [`VrSession::start`] either brings the backend session
//! fully up or returns an error and stays `Idle`. A failed probe
//! is not a state — it is a [`crate::runtime::RuntimeInfo`] with
//! `available: false`, and `start` refuses from it.

use crate::pose::Pose;
use crate::runtime::{
    ControllerState, Hand, RuntimeInfo, StereoFrame, TrackingState, XrRuntimeBackend,
};
use crate::scene;
use crate::{ReferenceSpace, VrError, DEFAULT_FAR_M, DEFAULT_IPD_M, DEFAULT_NEAR_M};
use engine_core::Scene;
use serde::{Deserialize, Serialize};

/// Which backend a session should use. `Auto` is the default:
/// the real OpenXR backend when the feature is compiled in, the
/// null backend otherwise. `Mock` is explicit-only — nothing in
/// the engine ever picks it by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendChoice {
    Auto,
    Headset,
    Mock,
    Null,
}

impl Default for BackendChoice {
    fn default() -> Self {
        BackendChoice::Auto
    }
}

/// Session configuration. Serde data — the editor stores it in
/// the project-adjacent session state (NOT in the project JSON:
/// VR is a per-machine, per-session setting, like the AI gates).
/// VR is OFF by default (`enabled: false`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VrConfig {
    /// Master enable checkbox. `false` = VR does nothing, even
    /// if a runtime is present.
    pub enabled: bool,
    /// Which backend to use (dropdown).
    pub backend: BackendChoice,
    /// Eye separation in metres (50–80 mm, default 63 mm).
    ///
    /// Honest scope: this value drives the mock backend and the
    /// `stereo_views` math. In Headset mode it is IGNORED — the
    /// runtime-located eye poses already encode the headset's
    /// physical IPD, and the hardware owns it. The panel says so
    /// (see `vr_panel::VrPanelState::set_mode`); do not present
    /// this slider as changing anything on a real headset.
    pub ipd_m: f32,
    /// Near clip plane in metres.
    pub near_m: f32,
    /// Far clip plane in metres.
    pub far_m: f32,
    /// Reference space poses are tracked in (dropdown).
    pub reference_space: ReferenceSpace,
    /// Render scale multiplier on the runtime's recommended view
    /// size (0.5–2.0, default 1.0).
    pub render_scale: f32,
}

impl Default for VrConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            backend: BackendChoice::Auto,
            ipd_m: DEFAULT_IPD_M,
            near_m: DEFAULT_NEAR_M,
            far_m: DEFAULT_FAR_M,
            reference_space: ReferenceSpace::Local,
            render_scale: 1.0,
        }
    }
}

impl VrConfig {
    /// Validate + clamp in place. Invalid values are clamped to
    /// range (IPD / render scale / clip planes) or rejected
    /// (near >= far, non-finite numbers).
    pub fn validate(&mut self) -> Result<(), VrError> {
        if !self.ipd_m.is_finite()
            || !self.near_m.is_finite()
            || !self.far_m.is_finite()
            || !self.render_scale.is_finite()
        {
            return Err(VrError::InvalidSetting(
                "vr",
                "non-finite number in VR config".to_string(),
            ));
        }
        self.ipd_m = self.ipd_m.clamp(0.050, 0.080);
        self.render_scale = self.render_scale.clamp(0.5, 2.0);
        if self.near_m <= 0.0 {
            return Err(VrError::InvalidSetting(
                "near_m",
                "near clip plane must be > 0".to_string(),
            ));
        }
        if self.far_m <= self.near_m {
            return Err(VrError::InvalidSetting(
                "far_m",
                "far clip plane must be > near clip plane".to_string(),
            ));
        }
        Ok(())
    }
}

/// Session lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    /// No session. The only state `start` may run from.
    Idle,
    /// A session is running and producing frames.
    Running,
}

/// One live VR session: a backend plus the lifecycle around it.
///
/// The session owns the "last known good" head pose: when a
/// frame reports `Limited`/`Lost` head tracking, the camera
/// keeps the last valid pose instead of jumping to a stale or
/// zero pose (a jump mid-frame is how VR makes people sick).
pub struct VrSession {
    config: VrConfig,
    backend: Box<dyn XrRuntimeBackend>,
    state: SessionState,
    runtime_info: Option<RuntimeInfo>,
    /// Last frame with valid head tracking, if any.
    last_good_frame: Option<StereoFrame>,
    /// Frames produced since `start` (counts frames the backend
    /// actually delivered, not ticks).
    pub frames_produced: u64,
    /// Frames dropped because head tracking was lost.
    pub frames_tracking_lost: u64,
}

// Manual `Debug`: the backend is a trait object with no `Debug`
// bound, so only its name + the session's own state are shown.
// (The editor holds a live session inside `EditorState`, which
// derives `Debug`, so this impl is load-bearing.)
impl std::fmt::Debug for VrSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VrSession")
            .field("config", &self.config)
            .field("backend", &self.backend.name())
            .field("state", &self.state)
            .field("frames_produced", &self.frames_produced)
            .field("frames_tracking_lost", &self.frames_tracking_lost)
            .finish()
    }
}

impl VrSession {
    /// Build a session for a config. The backend is chosen from
    /// `config.backend`; `Auto`/`Headset` build the real OpenXR
    /// backend when the feature is on, the null backend when it
    /// is off (probe then reports unavailable, honestly).
    pub fn new(config: VrConfig) -> Result<Self, VrError> {
        let backend = match config.backend {
            BackendChoice::Mock => {
                Box::new(crate::runtime::MockRuntime::new()) as Box<dyn XrRuntimeBackend>
            }
            BackendChoice::Null => {
                Box::new(crate::runtime::NullRuntime) as Box<dyn XrRuntimeBackend>
            }
            BackendChoice::Auto | BackendChoice::Headset => crate::openxr_backend::make_backend()?,
        };
        Self::with_backend(config, backend)
    }

    /// Build a session around a caller-supplied backend. This is
    /// the path the renderer uses: it builds an
    /// [`crate::openxr_backend::OpenXrRuntime`], installs its
    /// Vulkan handles (and a [`crate::openxr_backend::StereoSubmitter`])
    /// on it, and hands it here — `new` cannot do that, because
    /// the handles only exist once the renderer owns a device.
    pub fn with_backend(
        config: VrConfig,
        backend: Box<dyn XrRuntimeBackend>,
    ) -> Result<Self, VrError> {
        let mut config = config;
        config.validate()?;
        Ok(Self {
            config,
            backend,
            state: SessionState::Idle,
            runtime_info: None,
            last_good_frame: None,
            frames_produced: 0,
            frames_tracking_lost: 0,
        })
    }

    pub fn config(&self) -> &VrConfig {
        &self.config
    }

    pub fn backend_name(&self) -> &'static str {
        self.backend.name()
    }

    /// Install the renderer that draws each eye, on the
    /// session's backend. This is the path for a session built
    /// with [`VrSession::new`]: `new` cannot take a submitter
    /// (the renderer's device does not exist yet when the
    /// session is configured), so the renderer installs its
    /// [`crate::openxr_backend::StereoSubmitter`] once it owns
    /// one. Refused by backends with no stereo slot (mock,
    /// null) and while a session is running — install before
    /// `start`.
    pub fn install_submitter(
        &mut self,
        submitter: Box<dyn crate::openxr_backend::StereoSubmitter>,
    ) -> Result<(), VrError> {
        self.backend.install_submitter(submitter)
    }

    /// Install the renderer's Vulkan handles on the session's
    /// backend (same install path as [`Self::install_submitter`]:
    /// refused by backends with no Vulkan session, and while a
    /// session is running — install before `start`).
    pub fn install_vulkan_handles(
        &mut self,
        handles: crate::openxr_backend::VulkanHandles,
    ) -> Result<(), VrError> {
        self.backend.install_vulkan_handles(handles)
    }

    /// Fire a haptic pulse on one controller (see
    /// [`crate::runtime::XrRuntimeBackend::trigger_haptic`]).
    pub fn trigger_haptic(
        &mut self,
        hand: Hand,
        amplitude: f32,
        duration_ms: u32,
    ) -> Result<(), VrError> {
        self.backend.trigger_haptic(hand, amplitude, duration_ms)
    }

    /// The backend's last controller-input error, if any (see
    /// [`crate::runtime::XrRuntimeBackend::last_input_error`]).
    pub fn last_input_error(&self) -> Option<String> {
        self.backend.last_input_error()
    }

    /// Interaction profiles the backend bound controller actions
    /// to (see [`crate::runtime::XrRuntimeBackend::bound_interaction_profiles`]).
    pub fn bound_interaction_profiles(&self) -> Vec<&'static str> {
        self.backend.bound_interaction_profiles()
    }

    /// The last runtime session state the backend observed (see
    /// [`crate::runtime::XrRuntimeBackend::runtime_session_state`]).
    pub fn runtime_session_state(&self) -> Option<&'static str> {
        self.backend.runtime_session_state()
    }

    pub fn state(&self) -> SessionState {
        self.state
    }

    pub fn is_running(&self) -> bool {
        self.state == SessionState::Running
    }

    /// Last probe result, if [`VrSession::probe`] has run.
    pub fn runtime_info(&self) -> Option<&RuntimeInfo> {
        self.runtime_info.as_ref()
    }

    /// Detect the runtime. Cheap, side-effect free, safe to call
    /// on every editor tick (the panel calls it on refresh).
    /// Returns the probe result; a `false` result is normal on a
    /// machine with no runtime.
    pub fn probe(&mut self) -> &RuntimeInfo {
        let info = self.backend.probe();
        self.runtime_info = Some(info);
        self.runtime_info.as_ref().unwrap()
    }

    /// Start the session. Requires `config.enabled` and a
    /// successful probe (`available: true`); otherwise returns
    /// [`VrError::RuntimeUnavailable`] and stays `Idle`. On
    /// success the state is `Running`.
    pub fn start(&mut self) -> Result<(), VrError> {
        if self.state != SessionState::Idle {
            return Err(VrError::WrongState(self.state, "Idle"));
        }
        if !self.config.enabled {
            return Err(VrError::InvalidSetting(
                "enabled",
                "VR is off — enable it in the VR panel before starting a session".to_string(),
            ));
        }
        let info = self.probe().clone();
        if !info.available {
            return Err(VrError::RuntimeUnavailable(
                info.reason
                    .unwrap_or_else(|| "no OpenXR runtime found".to_string()),
            ));
        }
        self.backend.begin_session(&self.config)?;
        self.state = SessionState::Running;
        self.last_good_frame = None;
        self.frames_produced = 0;
        self.frames_tracking_lost = 0;
        Ok(())
    }

    /// End the session. Idempotent: safe to call from `Idle`.
    pub fn stop(&mut self) {
        self.backend.end_session();
        self.state = SessionState::Idle;
        self.last_good_frame = None;
    }

    /// Produce the next frame, if one is due. Returns `Ok(None)`
    /// when no frame is due yet. On a frame with valid head
    /// tracking the frame is remembered as the last good frame;
    /// on a lost-tracking frame the returned frame is replaced
    /// by the last good frame's poses (with the new frame index)
    /// so the camera never jumps — and the loss is counted.
    /// If a poll error accompanies backend shutdown, the session is stopped too.
    pub fn poll_frame(&mut self) -> Result<Option<StereoFrame>, VrError> {
        if self.state != SessionState::Running {
            return Err(VrError::NotRunning);
        }
        let frame = match self.backend.poll_frame() {
            Ok(frame) => frame,
            Err(error) => {
                if !self.backend.is_session_running() {
                    self.stop();
                }
                return Err(error);
            }
        };
        let Some(frame) = frame else {
            return Ok(None);
        };
        self.frames_produced += 1;
        if frame.head_tracking == TrackingState::Valid && frame.head.is_valid() {
            self.last_good_frame = Some(frame.clone());
            Ok(Some(frame))
        } else {
            self.frames_tracking_lost += 1;
            match &self.last_good_frame {
                Some(last) => {
                    let mut held = last.clone();
                    held.frame_index = frame.frame_index;
                    held.predicted_display_time_ns = frame.predicted_display_time_ns;
                    held.head_tracking = frame.head_tracking;
                    Ok(Some(held))
                }
                None => Ok(Some(frame)),
            }
        }
    }

    /// Last frame with valid head tracking, if any.
    pub fn last_good_frame(&self) -> Option<&StereoFrame> {
        self.last_good_frame.as_ref()
    }

    /// Current controller state from the last good frame (or
    /// `None` before the first valid frame). The scripting seam:
    /// scripts read controller objects from the scene instead
    /// (see [`scene::sync_controllers_to_scene`]); this is the
    /// direct accessor for the editor / input system.
    pub fn controller_state(&self, hand: Hand) -> Option<ControllerState> {
        self.last_good_frame.as_ref().map(|f| *f.controller(hand))
    }

    /// Current head pose from the last good frame (or `None`
    /// before the first valid frame).
    pub fn head_pose(&self) -> Option<Pose> {
        self.last_good_frame.as_ref().map(|f| f.head)
    }

    /// Move the latest tracking data into a scene: head pose
    /// drives the camera object, controller poses drive the
    /// `vr_controller_*` objects. No-op before the first valid
    /// frame. This is what the play loop calls once per VR frame,
    /// after `poll_frame`.
    pub fn apply_to_scene(&self, scene: &mut Scene) {
        if let Some(frame) = &self.last_good_frame {
            scene::apply_head_pose_to_scene(scene, &frame.head);
            scene::sync_controllers_to_scene(scene, &frame.controllers);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enabled_mock_config() -> VrConfig {
        VrConfig {
            enabled: true,
            backend: BackendChoice::Mock,
            // Stage space: poses are floor-relative, so the
            // mock head starts at standing eye height (1.6 m)
            // — the value the scene-driving tests assert on.
            reference_space: crate::ReferenceSpace::Stage,
            ..VrConfig::default()
        }
    }

    #[test]
    fn config_defaults_are_off_and_valid() {
        let mut cfg = VrConfig::default();
        assert!(!cfg.enabled);
        assert_eq!(cfg.backend, BackendChoice::Auto);
        assert!((cfg.ipd_m - 0.063).abs() < 1e-6);
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn config_validation_clamps_and_rejects() {
        let mut cfg = VrConfig {
            ipd_m: 0.5,
            render_scale: 9.0,
            ..VrConfig::default()
        };
        cfg.validate().unwrap();
        assert!((cfg.ipd_m - 0.080).abs() < 1e-6);
        assert!((cfg.render_scale - 2.0).abs() < 1e-6);
        let mut bad = VrConfig {
            near_m: 10.0,
            far_m: 1.0,
            ..VrConfig::default()
        };
        assert!(matches!(
            bad.validate(),
            Err(VrError::InvalidSetting("far_m", _))
        ));
        let mut bad2 = VrConfig {
            near_m: 0.0,
            ..VrConfig::default()
        };
        assert!(matches!(
            bad2.validate(),
            Err(VrError::InvalidSetting("near_m", _))
        ));
        let mut bad3 = VrConfig {
            ipd_m: f32::NAN,
            ..VrConfig::default()
        };
        assert!(bad3.validate().is_err());
    }

    #[test]
    fn session_lifecycle_mock() {
        let mut session = VrSession::new(enabled_mock_config()).unwrap();
        assert_eq!(session.state(), SessionState::Idle);
        // Poll before start is an error, not a panic.
        assert!(matches!(session.poll_frame(), Err(VrError::NotRunning)));
        assert!(session.probe().available);
        session.start().unwrap();
        assert!(session.is_running());
        // Double start is refused.
        assert!(matches!(session.start(), Err(VrError::WrongState(_, _))));
        let f = session.poll_frame().unwrap().unwrap();
        assert_eq!(f.frame_index, 0);
        assert_eq!(session.frames_produced, 1);
        assert!(session.head_pose().is_some());
        assert!(session.controller_state(Hand::Left).is_some());
        session.stop();
        assert_eq!(session.state(), SessionState::Idle);
        session.stop(); // idempotent
        assert!(matches!(session.poll_frame(), Err(VrError::NotRunning)));
    }

    #[test]
    fn runtime_exit_during_poll_reconciles_state_and_allows_restart() {
        struct ExitingBackend {
            running: bool,
        }
        impl XrRuntimeBackend for ExitingBackend {
            fn name(&self) -> &'static str {
                "exiting-test"
            }
            fn probe(&self) -> RuntimeInfo {
                RuntimeInfo {
                    available: true,
                    name: "exiting-test".into(),
                    version: "0".into(),
                    reason: None,
                    recommended_view_size: (64, 64),
                    horizontal_fov_deg: Some(90.0),
                }
            }
            fn begin_session(&mut self, _config: &VrConfig) -> Result<(), VrError> {
                self.running = true;
                Ok(())
            }
            fn end_session(&mut self) {
                self.running = false;
            }
            fn is_session_running(&self) -> bool {
                self.running
            }
            fn poll_frame(&mut self) -> Result<Option<StereoFrame>, VrError> {
                self.running = false;
                Err(VrError::OpenXr("runtime session ended (EXITING)".into()))
            }
        }

        let mut session = VrSession::with_backend(
            enabled_mock_config(),
            Box::new(ExitingBackend { running: false }),
        )
        .unwrap();
        session.start().unwrap();
        assert!(matches!(session.poll_frame(), Err(VrError::OpenXr(_))));
        assert_eq!(session.state(), SessionState::Idle);
        session
            .start()
            .expect("session should restart after runtime exit");
        assert!(session.is_running());
    }

    #[test]
    fn session_refuses_to_start_when_vr_is_off() {
        let mut session = VrSession::new(VrConfig {
            enabled: false,
            backend: BackendChoice::Mock,
            ..VrConfig::default()
        })
        .unwrap();
        assert!(matches!(
            session.start(),
            Err(VrError::InvalidSetting("enabled", _))
        ));
        assert_eq!(session.state(), SessionState::Idle);
    }

    #[test]
    fn session_refuses_to_start_with_no_runtime() {
        let mut session = VrSession::new(VrConfig {
            enabled: true,
            backend: BackendChoice::Null,
            ..VrConfig::default()
        })
        .unwrap();
        assert!(!session.probe().available);
        assert!(matches!(
            session.start(),
            Err(VrError::RuntimeUnavailable(_))
        ));
        assert_eq!(session.state(), SessionState::Idle);
    }

    #[test]
    fn lost_tracking_holds_the_last_good_pose() {
        // A backend that yields one valid frame then lost frames.
        struct Flaky {
            n: u64,
            running: bool,
        }
        impl XrRuntimeBackend for Flaky {
            fn name(&self) -> &'static str {
                "flaky-test"
            }
            fn probe(&self) -> RuntimeInfo {
                RuntimeInfo {
                    available: true,
                    name: "flaky".into(),
                    version: "0".into(),
                    reason: None,
                    recommended_view_size: (64, 64),
                    horizontal_fov_deg: Some(90.0),
                }
            }
            fn begin_session(&mut self, _c: &VrConfig) -> Result<(), VrError> {
                self.running = true;
                Ok(())
            }
            fn end_session(&mut self) {
                self.running = false;
            }
            fn is_session_running(&self) -> bool {
                self.running
            }
            fn poll_frame(&mut self) -> Result<Option<StereoFrame>, VrError> {
                let good = Pose::from_position_euler([1.0, 1.6, 2.0], 0.0, 0.5, 0.0);
                let bad = Pose {
                    position: [0.0; 3],
                    orientation: [0.0, 0.0, 0.0, 1.0],
                };
                let (head, tracking) = if self.n == 0 {
                    (good, TrackingState::Valid)
                } else {
                    (bad, TrackingState::Lost)
                };
                let frame = StereoFrame {
                    frame_index: self.n,
                    predicted_display_time_ns: self.n as i64 * 20_000_000,
                    should_render: true,
                    head,
                    head_tracking: tracking,
                    views: crate::views::stereo_views(
                        &head,
                        DEFAULT_IPD_M,
                        crate::views::Fov::symmetric(0.8),
                        (64, 64),
                    ),
                    controllers: [
                        ControllerState {
                            hand: Hand::Left,
                            pose: Pose::identity(),
                            tracking,
                            trigger: 0.0,
                            grip: 0.0,
                            thumbstick: [0.0, 0.0],
                            buttons: 0,
                        },
                        ControllerState {
                            hand: Hand::Right,
                            pose: Pose::identity(),
                            tracking,
                            trigger: 0.0,
                            grip: 0.0,
                            thumbstick: [0.0, 0.0],
                            buttons: 0,
                        },
                    ],
                };
                self.n += 1;
                Ok(Some(frame))
            }
        }
        let mut session = VrSession {
            config: enabled_mock_config(),
            backend: Box::new(Flaky {
                n: 0,
                running: false,
            }),
            state: SessionState::Idle,
            runtime_info: None,
            last_good_frame: None,
            frames_produced: 0,
            frames_tracking_lost: 0,
        };
        session.start().unwrap();
        let first = session.poll_frame().unwrap().unwrap();
        assert_eq!(first.head.position, [1.0, 1.6, 2.0]);
        // Lost frame: the camera pose stays at the last good one.
        let held = session.poll_frame().unwrap().unwrap();
        assert_eq!(held.head.position, [1.0, 1.6, 2.0]);
        assert_eq!(held.frame_index, 1);
        assert_eq!(session.frames_tracking_lost, 1);
    }

    #[test]
    fn install_submitter_and_handles_refused_by_mock_backend() {
        use crate::openxr_backend::{StereoSubmitter, VulkanHandles};
        use crate::views::{Eye, EyeView};
        struct Dummy;
        impl StereoSubmitter for Dummy {
            fn draw_eye(
                &mut self,
                _eye: Eye,
                _view: &EyeView,
                _vk_image: *const std::ffi::c_void,
                _image_index: u32,
            ) -> Result<(), VrError> {
                Ok(())
            }
        }
        let mut session = VrSession::new(enabled_mock_config()).unwrap();
        assert!(session.install_submitter(Box::new(Dummy)).is_err());
        assert!(session
            .install_vulkan_handles(VulkanHandles {
                instance: std::ptr::null(),
                physical_device: std::ptr::null(),
                device: std::ptr::null(),
                queue_family_index: 0,
                queue_index: 0,
            })
            .is_err());
        // The mock still works after the refused installs.
        session.start().unwrap();
        assert!(session.poll_frame().unwrap().is_some());
    }

    #[test]
    fn trigger_haptic_ok_on_mock_session() {
        let mut session = VrSession::new(enabled_mock_config()).unwrap();
        session.start().unwrap();
        assert!(session.trigger_haptic(Hand::Left, 0.5, 50).is_ok());
        assert!(session.trigger_haptic(Hand::Right, 1.0, 200).is_ok());
        assert!(session.last_input_error().is_none());
        assert!(session.bound_interaction_profiles().is_empty());
        assert!(session.runtime_session_state().is_none());
    }

    #[test]
    fn session_debug_shows_backend_and_state() {
        let session = VrSession::new(enabled_mock_config()).unwrap();
        let debug = format!("{:?}", session);
        assert!(debug.contains("VrSession"));
        assert!(debug.contains("mock"));
        assert!(debug.contains("Idle"));
    }

    #[test]
    #[cfg(feature = "openxr")]
    fn install_submitter_and_handles_accepted_by_real_backend() {
        use crate::openxr_backend::{OpenXrRuntime, StereoSubmitter, VulkanHandles};
        use crate::views::{Eye, EyeView};
        struct Dummy;
        impl StereoSubmitter for Dummy {
            fn draw_eye(
                &mut self,
                _eye: Eye,
                _view: &EyeView,
                _vk_image: *const std::ffi::c_void,
                _image_index: u32,
            ) -> Result<(), VrError> {
                Ok(())
            }
        }
        // Direct backend install…
        let mut backend = OpenXrRuntime::new();
        assert!(backend.install_submitter(Box::new(Dummy)).is_ok());
        assert!(backend
            .install_vulkan_handles(VulkanHandles {
                instance: std::ptr::null(),
                physical_device: std::ptr::null(),
                device: std::ptr::null(),
                queue_family_index: 0,
                queue_index: 0,
            })
            .is_ok());
        // …and the session-level install path delegates to it.
        let mut session =
            VrSession::with_backend(enabled_mock_config(), Box::new(OpenXrRuntime::new())).unwrap();
        assert!(session.install_submitter(Box::new(Dummy)).is_ok());
        assert!(session
            .install_vulkan_handles(VulkanHandles {
                instance: std::ptr::null(),
                physical_device: std::ptr::null(),
                device: std::ptr::null(),
                queue_family_index: 0,
                queue_index: 0,
            })
            .is_ok());
        // Re-installing replaces the previous submitter/handles.
        assert!(session.install_submitter(Box::new(Dummy)).is_ok());
    }

    #[test]
    fn apply_to_scene_drives_camera_and_controllers() {
        use engine_core::{GameObject, ObjectKind};
        let mut session = VrSession::new(enabled_mock_config()).unwrap();
        session.start().unwrap();
        session.poll_frame().unwrap().unwrap();
        let mut scene = Scene {
            name: "test".into(),
            objects: vec![GameObject {
                id: "cam".into(),
                name: "Main Camera".into(),
                kind: ObjectKind::Camera,
                asset: None,
                position: engine_core::Vec3::zero(),
                rotation: engine_core::Vec3::zero(),
                scale: engine_core::Vec3::new(1.0, 1.0, 1.0),
                visible: true,
                physics: Default::default(),
                behaviours: Default::default(),
                light: None,
                camera_settings: Some(Default::default()),
                material: Default::default(),
                auto_collider: Default::default(),
                video: None,
                enemy: None,
                soft_body: None,
            }],
            events: vec![],
            active_camera_id: Some("cam".into()),
            background: [0.0; 3],
            lighting_quality: Default::default(),
            frame_gen: Default::default(),
            respawn_point: None,
        };
        session.apply_to_scene(&mut scene);
        let cam = scene.objects.iter().find(|o| o.id == "cam").unwrap();
        // Mock head starts at (0, 1.6, 0.15): the camera moved there.
        assert!((cam.position.y - 1.6).abs() < 1e-6);
        assert!((cam.position.z - 0.15).abs() < 1e-6);
        // Controller objects were created and placed.
        assert!(scene.objects.iter().any(|o| o.id == "vr_controller_left"));
        assert!(scene.objects.iter().any(|o| o.id == "vr_controller_right"));
    }
}
