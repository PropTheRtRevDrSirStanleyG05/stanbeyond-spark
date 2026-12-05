//! VR/XR via OpenXR for STANBEYOND Spark (launch item 36).
//!
//! # What this crate is
//!
//! The engine's VR/XR layer: a session lifecycle, stereo
//! (per-eye) view computation, and a head/hand tracking pipeline
//! that feeds poses into the engine's own scene model
//! (`engine-core` `Scene` / `GameObject`). It does not yet render the
//! scene stereoscopically: standard scene rendering resolves an active
//! camera for single-view renders, but the OpenXR path has no stereo
//! submitter.
//!
//! - Head pose drives the scene camera: [`scene::apply_head_pose_to_scene`]
//!   writes the head pose into the scene's `Camera` object (creating
//!   a `vr_head_camera` object when the scene has none) and makes it
//!   the active camera (`Scene.active_camera_id`). Per-eye views come from
//!   [`views::stereo_views`]: the head pose offset by ±IPD/2 along
//!   the head's right axis, each with its own asymmetric
//!   projection matrix ([`views::projection_matrix_vulkan`]); these
//!   matrices are submitted for rendering only when a
//!   [`openxr_backend::StereoSubmitter`] is installed.
//! - Controller poses are exposed to the scene and to scripts:
//!   [`scene::sync_controllers_to_scene`] keeps
//!   `vr_controller_left` / `vr_controller_right` objects in sync
//!   with the tracked poses, so Lua/Basic scripts can read them
//!   with the existing `get_object` calls, and
//!   [`session::VrSession::controller_state`] gives the raw
//!   trigger/grip/thumbstick state. The real backend fills those
//!   states from an OpenXR action set (grip poses, trigger /
//!   squeeze floats, thumbstick, X/A/Y/B/menu buttons, haptics);
//!   [`session::VrSession::trigger_haptic`] fires a pulse.
//! - Dropdowns/checkboxes only, like every other panel: the
//!   editor's VR panel (`crates/editor/src/vr_panel.rs`) is a
//!   mode dropdown (Off / Mock preview / Headset) plus an enable
//!   checkbox plus an IPD value. VR is OFF by default. No node
//!   graph anywhere. No built-in AI. The IPD value drives Mock
//!   preview only — in Headset mode the headset owns the IPD
//!   (the runtime-located eye poses already encode it) and the
//!   panel says so.
//!
//! # Graceful degradation (binding)
//!
//! When no XR runtime is present the engine must still build,
//! launch and run normally — VR is simply unavailable. That is
//! what [`runtime::NullRuntime`] and the `Auto` backend choice do:
//! [`session::VrSession::probe`] reports
//! [`runtime::RuntimeInfo`] with `available: false` and a reason,
//! [`session::VrSession::start`] refuses with
//! [`VrError::RuntimeUnavailable`], and nothing crashes or blocks
//! the editor. The `openxr` crate loads the system loader
//! dynamically at runtime, so no runtime is needed at link time.
//!
//! # Backends
//!
//! [`runtime::XrRuntimeBackend`] is the seam. Three backends:
//!
//! - [`runtime::NullRuntime`] — always unavailable (no runtime).
//! - [`runtime::MockRuntime`] — scripted deterministic poses for
//!   tests and for the editor's Mock-preview mode; it renders
//!   headless stereo frames (frame counter + per-eye views +
//!   poses) with no runtime at all. It is NEVER chosen silently:
//!   only the explicit `BackendChoice::Mock` / Mock-preview mode
//!   uses it.
//! - [`openxr_backend::OpenXrRuntime`] (feature `openxr`, default
//!   on) — the real binding: loads the loader, creates an
//!   instance, enumerates the HMD system and the stereo view
//!   configuration, and creates a session. Session creation needs
//!   the renderer's Vulkan handles
//!   ([`openxr_backend::VulkanHandles`], supplied by the renderer
//!   from wgpu); without them `begin_session` returns
//!   [`VrError::GraphicsBindingRequired`] instead of pretending.
//!   The swapchain/composition submission seam is
//!   [`openxr_backend::StereoSubmitter`]: the renderer implements
//!   it by drawing the scene twice (once per eye view) into the
//!   OpenXR swapchain images and submitting the projection layer.
//!   The renderer installs its submitter + Vulkan handles on a
//!   session built with [`session::VrSession::new`] through
//!   [`session::VrSession::install_submitter`] /
//!   [`session::VrSession::install_vulkan_handles`] (or hands a
//!   pre-configured backend to [`session::VrSession::with_backend`]).
//!
//! # Honesty bar (binding, spec §3f item 36)
//!
//! VR/XR is NOT claimed working until tested on real XR hardware
//! or at minimum a runtime emulator. See `README.md` for exactly
//! what was proven (crate tests, emulator runs) and what still
//! needs real hardware. The `MockRuntime` proves the session /
//! pose / stereo math end to end, never that a headset works.

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub mod openxr_backend;
pub mod pose;
pub mod runtime;
pub mod scene;
pub mod session;
pub mod views;

pub use pose::Pose;
pub use runtime::{ControllerState, Hand, RuntimeInfo, StereoFrame, TrackingState};
pub use session::{BackendChoice, SessionState, VrConfig, VrSession};
pub use views::{Eye, EyeView, Fov, StereoViews};

#[derive(Debug, Error)]
pub enum VrError {
    #[error("no OpenXR runtime is available: {0}")]
    RuntimeUnavailable(String),
    #[error("VR session has not been probed yet — call VrSession::probe() first")]
    NotProbed,
    #[error("VR session is already running")]
    AlreadyRunning,
    #[error("VR session is not running")]
    NotRunning,
    #[error("VR session is in state {0:?} — expected {1}")]
    WrongState(SessionState, &'static str),
    #[error("a VR session needs the renderer's Vulkan handles (instance, physical device, device, queue) — the renderer has not supplied them yet; see openxr_backend::VulkanHandles")]
    GraphicsBindingRequired,
    #[error("OpenXR call failed: {0}")]
    OpenXr(String),
    #[error("invalid VR setting {0}: {1}")]
    InvalidSetting(&'static str, String),
    #[error("the openxr cargo feature is disabled in this build — rebuild with default features for the real OpenXR backend")]
    OpenXrFeatureDisabled,
    #[error("serde error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// How far apart the eyes are, in metres. Default 63 mm — the
/// population mean; the editor exposes it as a value in the VR
/// panel (clamped 50–80 mm).
pub const DEFAULT_IPD_M: f32 = 0.063;

/// Near / far clip planes for the per-eye projection matrices.
pub const DEFAULT_NEAR_M: f32 = 0.05;
pub const DEFAULT_FAR_M: f32 = 1000.0;

/// Reference space the runtime tracks poses in. `Local` is the
/// standing/seated origin the runtime picks at session start;
/// `Stage` is a room-scale bounded play area (may be unsupported
/// on runtimes without guardian setup — the backend reports that
/// as `RuntimeUnavailable` at session start, never silently).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceSpace {
    Local,
    Stage,
}

impl Default for ReferenceSpace {
    fn default() -> Self {
        ReferenceSpace::Local
    }
}
