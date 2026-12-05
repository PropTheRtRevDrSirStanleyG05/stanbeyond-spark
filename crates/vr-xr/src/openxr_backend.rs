//! The real OpenXR backend (feature `openxr`, default on) plus
//! the renderer seams it needs.
//!
//! ## What is real here
//!
//! - [`OpenXrRuntime::probe`]: loads the system loader
//!   dynamically, creates an instance (`STANBEYOND Spark`,
//!   OpenXR 1.0), reads the runtime name/version, finds the HMD
//!   system, and enumerates the stereo view configuration
//!   (recommended per-eye size + FOV). All of it is real OpenXR
//!   API usage — against a runtime it returns real values; with
//!   no runtime it returns `available: false` with the loader's
//!   reason.
//! - Session creation: [`OpenXrRuntime::begin_session`] creates
//!   a Vulkan session from [`VulkanHandles`], creates the
//!   reference space, waits for the runtime's READY state, and
//!   begins the session. It also creates the stereo swapchain
//!   (one swapchain, two array layers, runtime-recommended size
//!   × render scale, first runtime-offered colour format) and
//!   the controller action set (poses, trigger/grip/thumbstick/
//!   buttons, haptics) with suggested bindings for the standard
//!   interaction profiles.
//! - Frame loop: `poll_frame` waits for and begins the frame,
//!   acquires + waits the swapchain image, locates the
//!   stereo views, syncs the controller actions and reads their
//!   states, hands each eye to the [`StereoSubmitter`]
//!   (the renderer), releases the image, and ends the frame
//!   with a projection layer.
//!
//! ## What is a seam, not a claim
//!
//! - The submitter is `None` until the renderer implements
//!   [`StereoSubmitter`] (wrap the raw `VkImage` as a wgpu HAL
//!   external texture, draw the scene with the eye's
//!   view/projection matrices). With no submitter the backend
//!   still runs the whole frame loop — wait / locate / end —
//!   but ends each frame with **no layers**, so the headset
//!   shows nothing while poses flow. That mode proves the
//!   session + pose pipeline against a runtime; it does not
//!   prove rendering. Never call that "VR works".
//! - Session creation needs the renderer's Vulkan handles.
//!   Without them `begin_session` returns
//!   [`crate::VrError::GraphicsBindingRequired`].
//! - The headless extension (`XR_MND_headless`, Monado) is NOT
//!   expressible through the `openxr` crate's safe session API
//!   (it requires a graphics binding type), so a headless
//!   session needs raw `openxr-sys` calls — the shipped path
//!   does not do that. The emulator probe is
//!   `examples/probe_runtime.rs` (probe only, no session);
//!   the session proof is `examples/vulkan_session.rs`, which
//!   runs against Monado's null compositor instead.

use crate::runtime::XrRuntimeBackend;
use crate::views::{Eye, EyeView};
use crate::VrError;
use std::ffi::c_void;

/// Rendering work to perform for an OpenXR frame. Kept independent
/// of OpenXR handles so the runtime's should-render contract is testable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameRenderPolicy {
    pub draw_eyes: bool,
    pub submit_projection: bool,
}

pub fn frame_render_policy(should_render: bool, has_submitter: bool) -> FrameRenderPolicy {
    FrameRenderPolicy {
        draw_eyes: should_render && has_submitter,
        submit_projection: should_render && has_submitter,
    }
}

enum FrameImageCommand {
    WaitFrame,
    BeginFrame,
    AcquireImage,
    WaitImage,
    ReleaseImage,
    EndWithoutLayers,
}

enum FrameImageValue<T, I> {
    State(T),
    Image(I),
    Unit,
}

fn start_frame_with_image<T, I, E>(
    mut command: impl FnMut(FrameImageCommand) -> Result<FrameImageValue<T, I>, E>,
) -> Result<(T, I), E> {
    let state = match command(FrameImageCommand::WaitFrame)? {
        FrameImageValue::State(state) => state,
        _ => unreachable!("wait-frame command must return a state"),
    };
    command(FrameImageCommand::BeginFrame)?;
    let image = match command(FrameImageCommand::AcquireImage) {
        Ok(FrameImageValue::Image(image)) => image,
        Ok(_) => unreachable!("acquire-image command must return an image"),
        Err(error) => {
            let _ = command(FrameImageCommand::EndWithoutLayers);
            return Err(error);
        }
    };
    match command(FrameImageCommand::WaitImage) {
        Ok(_) => Ok((state, image)),
        Err(error) => {
            let _ = command(FrameImageCommand::ReleaseImage);
            let _ = command(FrameImageCommand::EndWithoutLayers);
            Err(error)
        }
    }
}

#[cfg(test)]
mod policy_tests {
    use super::{
        frame_render_policy, start_frame_with_image, FrameImageCommand, FrameImageValue,
        FrameRenderPolicy,
    };

    #[test]
    fn non_rendering_frame_never_draws_or_submits_projection() {
        assert_eq!(
            frame_render_policy(false, true),
            FrameRenderPolicy {
                draw_eyes: false,
                submit_projection: false
            }
        );
    }

    #[test]
    fn rendering_frame_needs_submitter_for_draw_and_projection() {
        assert_eq!(
            frame_render_policy(true, true),
            FrameRenderPolicy {
                draw_eyes: true,
                submit_projection: true
            }
        );
        assert_eq!(
            frame_render_policy(true, false),
            FrameRenderPolicy {
                draw_eyes: false,
                submit_projection: false
            }
        );
    }

    #[test]
    fn frame_image_start_obeys_order_and_cleans_up_failures() {
        let mut calls = Vec::new();
        let result = start_frame_with_image(|step| {
            calls.push(match step {
                FrameImageCommand::WaitFrame => "wait frame",
                FrameImageCommand::BeginFrame => "begin frame",
                FrameImageCommand::AcquireImage => "acquire image",
                FrameImageCommand::WaitImage => "wait image",
                FrameImageCommand::ReleaseImage => "release image",
                FrameImageCommand::EndWithoutLayers => "end without layers",
            });
            Ok::<_, &str>(match step {
                FrameImageCommand::WaitFrame => FrameImageValue::State(7),
                FrameImageCommand::AcquireImage => FrameImageValue::Image(3),
                _ => FrameImageValue::Unit,
            })
        });
        assert_eq!(result.unwrap(), (7, 3));
        assert_eq!(
            calls,
            ["wait frame", "begin frame", "acquire image", "wait image"]
        );

        calls.clear();
        let result = start_frame_with_image(|step| {
            calls.push(match step {
                FrameImageCommand::WaitFrame => "wait frame",
                FrameImageCommand::BeginFrame => "begin frame",
                FrameImageCommand::AcquireImage => "acquire image",
                FrameImageCommand::WaitImage => "wait image",
                FrameImageCommand::ReleaseImage => "release image",
                FrameImageCommand::EndWithoutLayers => "end without layers",
            });
            if matches!(step, FrameImageCommand::AcquireImage) {
                return Err("acquire");
            }
            Ok::<_, &str>(match step {
                FrameImageCommand::WaitFrame => FrameImageValue::State(7),
                FrameImageCommand::AcquireImage => FrameImageValue::Image(3),
                _ => FrameImageValue::Unit,
            })
        });
        assert_eq!(result, Err("acquire"));
        assert_eq!(
            calls,
            [
                "wait frame",
                "begin frame",
                "acquire image",
                "end without layers"
            ]
        );

        calls.clear();
        let result = start_frame_with_image(|step| {
            calls.push(match step {
                FrameImageCommand::WaitFrame => "wait frame",
                FrameImageCommand::BeginFrame => "begin frame",
                FrameImageCommand::AcquireImage => "acquire image",
                FrameImageCommand::WaitImage => "wait image",
                FrameImageCommand::ReleaseImage => "release image",
                FrameImageCommand::EndWithoutLayers => "end without layers",
            });
            if matches!(step, FrameImageCommand::WaitImage) {
                return Err("wait image");
            }
            Ok::<_, &str>(match step {
                FrameImageCommand::WaitFrame => FrameImageValue::State(7),
                FrameImageCommand::AcquireImage => FrameImageValue::Image(3),
                _ => FrameImageValue::Unit,
            })
        });
        assert_eq!(result, Err("wait image"));
        assert_eq!(
            calls,
            [
                "wait frame",
                "begin frame",
                "acquire image",
                "wait image",
                "release image",
                "end without layers"
            ]
        );
    }
}

/// Raw Vulkan handles the renderer supplies so the OpenXR
/// session can share the engine's device. The renderer (wgpu)
/// owns these objects; the pointers must stay valid for the
/// whole session. This is the same set `XR_KHR_vulkan_enable2`
/// requires: instance, physical device, device, and the queue
/// family + queue index the engine renders on.
#[derive(Debug, Clone, Copy)]
pub struct VulkanHandles {
    pub instance: *const c_void,
    pub physical_device: *const c_void,
    pub device: *const c_void,
    pub queue_family_index: u32,
    pub queue_index: u32,
}

// Raw pointers are only ever passed through to the loader; the
// struct itself is plain data.
unsafe impl Send for VulkanHandles {}
unsafe impl Sync for VulkanHandles {}

/// The renderer side of the stereo frame: draw the current
/// scene for one eye into the swapchain image the runtime owns.
///
/// `vk_image` is the raw `VkImage` for `image_index` (one of
/// the swapchain's images); the renderer wraps it as an external
/// wgpu texture and draws the scene with `view`'s view and
/// projection matrices. `view` carries the eye's pose + FOV for
/// the frame being submitted.
pub trait StereoSubmitter {
    fn draw_eye(
        &mut self,
        eye: Eye,
        view: &EyeView,
        vk_image: *const c_void,
        image_index: u32,
    ) -> Result<(), VrError>;
}

/// Build the backend [`crate::session::VrSession`] uses for
/// `Auto` / `Headset`. With the `openxr` feature this is the
/// real binding; without it, an explicit error (the session
/// then reports "unavailable" honestly instead of silently
/// falling back to the mock).
#[cfg(all(feature = "openxr", not(target_family = "wasm")))]
pub fn make_backend() -> Result<Box<dyn XrRuntimeBackend>, VrError> {
    Ok(Box::new(OpenXrRuntime::new()))
}

#[cfg(any(not(feature = "openxr"), target_family = "wasm"))]
pub fn make_backend() -> Result<Box<dyn XrRuntimeBackend>, VrError> {
    Err(VrError::OpenXrFeatureDisabled)
}

// ---------------------------------------------------------------------------
// Real backend (feature `openxr`)
// ---------------------------------------------------------------------------

#[cfg(all(feature = "openxr", not(target_family = "wasm")))]
mod real {
    use super::*;
    use crate::pose::Pose;
    use crate::runtime::{ControllerState, Hand, RuntimeInfo, StereoFrame, TrackingState};
    use crate::session::VrConfig;
    use crate::views::{Fov, StereoViews};
    use crate::ReferenceSpace;
    use openxr as xr;

    /// The real OpenXR backend. Holds no live session until
    /// `begin_session`; `probe` is side-effect free apart from
    /// caching the one loader instance (see `ensure_instance`).
    pub struct OpenXrRuntime {
        vulkan_handles: Option<VulkanHandles>,
        submitter: Option<Box<dyn StereoSubmitter>>,
        live: Option<LiveSession>,
        frame_index: u64,
        config: Option<VrConfig>,
        /// The single loader instance this backend owns, shared
        /// by `probe` and `begin_session`. The loader refuses
        /// simultaneous `XrInstance`s on some runtimes (Monado
        /// reports `ERROR_LIMIT_REACHED`), so the backend must
        /// never create a second one while the first is alive —
        /// and callers that built their own instance (e.g. to
        /// create the Vulkan device) must drop it before the
        /// session starts; the Vulkan handles outlive it.
        cached_instance: std::cell::RefCell<Option<(xr::Instance, xr::SystemId)>>,
        /// Last runtime session state observed (READY, FOCUSED,
        /// VISIBLE, STOPPING, LOSS_PENDING, EXITING). Updated
        /// by every event drain; `None` before any session
        /// state has been observed.
        last_session_state: Option<xr::SessionState>,
        /// Horizontal FOV (degrees) from the most recently
        /// located views. The probe cannot read an FOV (the
        /// runtime only reports it on located views), so this
        /// is `None` until the first frame locates views — the
        /// probe reports "unknown" instead of 0.0 until then.
        located_fov_deg: std::cell::Cell<Option<f32>>,
        /// Last controller-input degradation (action sync or a
        /// per-action query failed and that frame's controllers
        /// came back `Lost`). `None` = input is healthy.
        input_error: Option<String>,
        /// Interaction profiles the last `begin_session`
        /// successfully bound controller actions to (e.g.
        /// `khr/simple_controller`). Kept after the session
        /// ends, so the panel can still report what was bound.
        profiles_bound: Vec<&'static str>,
    }

    struct LiveSession {
        _instance: xr::Instance,
        session: xr::Session<xr::Vulkan>,
        frame_waiter: xr::FrameWaiter,
        frame_stream: xr::FrameStream<xr::Vulkan>,
        space: xr::Space,
        swapchain: xr::Swapchain<xr::Vulkan>,
        /// Raw `VkImage` handles (`u64`) owned by the swapchain.
        swapchain_images: Vec<u64>,
        view_size: (u32, u32),
        /// Controller action set + actions, if creation
        /// succeeded. `None` only when the runtime refused
        /// action sets entirely (head tracking still works;
        /// controllers report `Lost`).
        actions: Option<ControllerActions>,
    }

    /// The controller input action set: one set, one action per
    /// input, subaction paths `/user/hand/left` + `/user/hand/right`.
    ///
    /// Button bit mapping (see `ControllerState::BUTTON_NAMES`):
    /// bit 0 trigger (value > 0.9), bit 1 squeeze (value > 0.9),
    /// bit 2 thumbstick click, bit 3 X/A, bit 4 Y/B, bit 5 menu.
    /// Bits 6 (system) and 7 (thumbrest) have no binding in the
    /// standard profiles and stay 0.
    struct ControllerActions {
        set: xr::ActionSet,
        pose: xr::Action<xr::Posef>,
        trigger: xr::Action<f32>,
        squeeze: xr::Action<f32>,
        thumbstick: xr::Action<xr::Vector2f>,
        thumbstick_click: xr::Action<bool>,
        button_ax: xr::Action<bool>,
        button_by: xr::Action<bool>,
        menu: xr::Action<bool>,
        haptic: xr::Action<xr::Haptic>,
        left_space: xr::Space,
        right_space: xr::Space,
        left_path: xr::Path,
        right_path: xr::Path,
    }

    /// Standard interaction profiles to suggest bindings for,
    /// in preference order. `khr/simple_controller` is the
    /// fallback every runtime is expected to support; the rest
    /// cover the common headsets. A profile the runtime does
    /// not know is skipped, never fatal — the session still
    /// runs and head tracking still works.
    const INTERACTION_PROFILES: [(&'static str, &'static str); 5] = [
        (
            "khr/simple_controller",
            "/interaction_profiles/khr/simple_controller",
        ),
        (
            "oculus/touch_controller",
            "/interaction_profiles/oculus/touch_controller",
        ),
        (
            "htc/vive_controller",
            "/interaction_profiles/htc/vive_controller",
        ),
        (
            "valve/index_controller",
            "/interaction_profiles/valve/index_controller",
        ),
        (
            "microsoft/motion_controller",
            "/interaction_profiles/microsoft/motion_controller",
        ),
    ];

    fn app_info() -> xr::ApplicationInfo<'static> {
        xr::ApplicationInfo {
            application_name: "STANBEYOND Spark",
            application_version: 1,
            engine_name: "STANBEYOND Spark",
            engine_version: 1,
            api_version: xr::sys::Version::new(1, 0, 0),
        }
    }

    /// Load the loader + create an instance + find the HMD
    /// system. Shared by `probe` and `begin_session`.
    ///
    /// The Vulkan graphics extensions are enabled when the
    /// runtime supports them (`khr_vulkan_enable2` preferred,
    /// legacy `khr_vulkan_enable` as fallback): without one of
    /// them the runtime refuses to create a Vulkan session, so
    /// enabling them here is what makes `begin_session` possible
    /// at all. A runtime with neither still probes fine — the
    /// session start is what fails, with the runtime's reason.
    fn load_instance() -> Result<(xr::Instance, xr::SystemId), VrError> {
        let entry = unsafe { xr::Entry::load() }.map_err(|e| {
            VrError::RuntimeUnavailable(format!(
                "OpenXR loader not found ({e:?}) — no runtime installed; install Monado or SteamVR and set XR_RUNTIME_JSON if needed"
            ))
        })?;
        let mut extensions = xr::ExtensionSet::default();
        if let Ok(supported) = entry.enumerate_extensions() {
            if supported.khr_vulkan_enable2 {
                extensions.khr_vulkan_enable2 = true;
            } else if supported.khr_vulkan_enable {
                extensions.khr_vulkan_enable = true;
            }
        }
        let instance = entry
            .create_instance(&app_info(), &extensions, &[])
            .map_err(|e| VrError::OpenXr(format!("create instance: {e:?}")))?;
        let system = instance
            .system(xr::FormFactor::HEAD_MOUNTED_DISPLAY)
            .map_err(|e| VrError::OpenXr(format!("no HMD system in this runtime: {e:?}")))?;
        Ok((instance, system))
    }

    impl OpenXrRuntime {
        pub fn new() -> Self {
            Self {
                vulkan_handles: None,
                submitter: None,
                live: None,
                frame_index: 0,
                config: None,
                cached_instance: std::cell::RefCell::new(None),
                last_session_state: None,
                located_fov_deg: std::cell::Cell::new(None),
                input_error: None,
                profiles_bound: Vec::new(),
            }
        }

        /// The backend's one loader instance, created on first
        /// use and shared by `probe` and `begin_session`.
        fn ensure_instance(&self) -> Result<(xr::Instance, xr::SystemId), VrError> {
            if let Some((instance, system)) = self.cached_instance.borrow().as_ref() {
                return Ok((instance.clone(), *system));
            }
            let pair = load_instance()?;
            *self.cached_instance.borrow_mut() = Some(pair.clone());
            Ok(pair)
        }

        /// Supply the renderer's Vulkan handles (see
        /// [`VulkanHandles`]). Required before `begin_session`.
        pub fn set_vulkan_handles(&mut self, handles: VulkanHandles) {
            self.vulkan_handles = Some(handles);
        }

        /// Install the renderer that draws each eye.
        pub fn set_submitter(&mut self, submitter: Box<dyn StereoSubmitter>) {
            self.submitter = Some(submitter);
        }

        /// Last runtime session state observed, if any.
        pub fn last_session_state(&self) -> Option<xr::SessionState> {
            self.last_session_state
        }

        /// Interaction profiles the last session bound
        /// controller actions to.
        pub fn bound_profiles(&self) -> &[&'static str] {
            &self.profiles_bound
        }

        /// Record a session state event. Terminal states are
        /// returned so the caller can end the session.
        fn note_session_state(&mut self, state: xr::SessionState) -> Option<xr::SessionState> {
            self.last_session_state = Some(state);
            match state {
                // FOCUSED / VISIBLE / IDLE / READY: the session
                // continues; the state is recorded and nothing
                // else happens. SYNCHRONIZED is not a state the
                // event stream reports for ending purposes.
                xr::SessionState::EXITING
                | xr::SessionState::STOPPING
                | xr::SessionState::LOSS_PENDING => Some(state),
                _ => None,
            }
        }
    }

    /// Full suggested-binding list for one interaction profile.
    /// See the comment in [`create_controller_actions`] for why
    /// each profile has its own list. Returns `Err` only when a
    /// path string itself is malformed (never for a profile the
    /// runtime dislikes — that surfaces at `suggest` time).
    #[allow(clippy::too_many_arguments)]
    fn bindings_for_profile<'a>(
        instance: &xr::Instance,
        profile: &str,
        pose: &'a xr::Action<xr::Posef>,
        trigger: &'a xr::Action<f32>,
        squeeze: &'a xr::Action<f32>,
        thumbstick: &'a xr::Action<xr::Vector2f>,
        thumbstick_click: &'a xr::Action<bool>,
        button_ax: &'a xr::Action<bool>,
        button_by: &'a xr::Action<bool>,
        menu: &'a xr::Action<bool>,
        haptic: &'a xr::Action<xr::Haptic>,
    ) -> Result<Vec<xr::Binding<'a>>, xr::sys::Result> {
        let input = |side: &str, path: &str| -> Result<xr::Path, xr::sys::Result> {
            instance.string_to_path(&format!("/user/hand/{side}/input/{path}"))
        };
        let output = |side: &str| -> Result<xr::Path, xr::sys::Result> {
            instance.string_to_path(&format!("/user/hand/{side}/output/haptic"))
        };
        let mut b: Vec<xr::Binding<'a>> = Vec::new();
        for side in ["left", "right"] {
            b.push(xr::Binding::new(pose, input(side, "grip/pose")?));
            b.push(xr::Binding::new(haptic, output(side)?));
            match profile {
                "khr/simple_controller" => {
                    // No trigger/squeeze/thumbstick on a simple
                    // controller; menu exists on both hands.
                    b.push(xr::Binding::new(menu, input(side, "menu/click")?));
                }
                "oculus/touch_controller" => {
                    b.push(xr::Binding::new(trigger, input(side, "trigger/value")?));
                    b.push(xr::Binding::new(squeeze, input(side, "squeeze/value")?));
                    b.push(xr::Binding::new(thumbstick, input(side, "thumbstick")?));
                    b.push(xr::Binding::new(
                        thumbstick_click,
                        input(side, "thumbstick/click")?,
                    ));
                    // X/Y on the left, A/B on the right; menu
                    // on the left only.
                    let (ax, by) = if side == "left" {
                        ("x", "y")
                    } else {
                        ("a", "b")
                    };
                    b.push(xr::Binding::new(
                        button_ax,
                        input(side, &format!("{ax}/click"))?,
                    ));
                    b.push(xr::Binding::new(
                        button_by,
                        input(side, &format!("{by}/click"))?,
                    ));
                    if side == "left" {
                        b.push(xr::Binding::new(menu, input(side, "menu/click")?));
                    }
                }
                "htc/vive_controller" => {
                    b.push(xr::Binding::new(trigger, input(side, "trigger/value")?));
                    // No squeeze on Vive; the thumbstick is the
                    // trackpad.
                    b.push(xr::Binding::new(thumbstick, input(side, "trackpad")?));
                    b.push(xr::Binding::new(
                        thumbstick_click,
                        input(side, "trackpad/click")?,
                    ));
                    b.push(xr::Binding::new(menu, input(side, "menu/click")?));
                }
                "valve/index_controller" => {
                    b.push(xr::Binding::new(trigger, input(side, "trigger/value")?));
                    b.push(xr::Binding::new(squeeze, input(side, "squeeze/value")?));
                    b.push(xr::Binding::new(thumbstick, input(side, "thumbstick")?));
                    b.push(xr::Binding::new(
                        thumbstick_click,
                        input(side, "thumbstick/click")?,
                    ));
                    // A/B on both hands (no X/Y on Index); the
                    // system button stands in for menu.
                    b.push(xr::Binding::new(button_ax, input(side, "a/click")?));
                    b.push(xr::Binding::new(button_by, input(side, "b/click")?));
                    b.push(xr::Binding::new(menu, input(side, "system/click")?));
                }
                "microsoft/motion_controller" => {
                    b.push(xr::Binding::new(trigger, input(side, "trigger/value")?));
                    b.push(xr::Binding::new(thumbstick, input(side, "thumbstick")?));
                    b.push(xr::Binding::new(
                        thumbstick_click,
                        input(side, "thumbstick/click")?,
                    ));
                    b.push(xr::Binding::new(menu, input(side, "menu/click")?));
                }
                _ => {}
            }
        }
        Ok(b)
    }

    /// Minimal binding list (grip pose + haptic): the fallback
    /// when a profile refuses the full list, so the pose still
    /// binds even if an input guess was wrong.
    fn minimal_bindings<'a>(
        instance: &xr::Instance,
        pose: &'a xr::Action<xr::Posef>,
        haptic: &'a xr::Action<xr::Haptic>,
    ) -> Result<Vec<xr::Binding<'a>>, xr::sys::Result> {
        let mut b = Vec::new();
        for side in ["left", "right"] {
            b.push(xr::Binding::new(
                pose,
                instance.string_to_path(&format!("/user/hand/{side}/input/grip/pose"))?,
            ));
            b.push(xr::Binding::new(
                haptic,
                instance.string_to_path(&format!("/user/hand/{side}/output/haptic"))?,
            ));
        }
        Ok(b)
    }

    /// Build the controller action set for a session: one set,
    /// one action per input, suggested bindings for the
    /// standard interaction profiles, action spaces for the
    /// grip poses, and attach to the session (attach must happen
    /// before `session.begin()`).
    ///
    /// Returns the actions plus the profiles that accepted
    /// bindings. A runtime that refuses action sets entirely
    /// returns an error — the caller treats that as "no
    /// controller input" rather than failing the session.
    fn create_controller_actions(
        instance: &xr::Instance,
        session: &xr::Session<xr::Vulkan>,
    ) -> Result<(ControllerActions, Vec<&'static str>), VrError> {
        let err = |what: &str, e: xr::sys::Result| {
            VrError::OpenXr(format!("controller action set ({what}): {e:?}"))
        };
        let set = instance
            .create_action_set("spark_gameplay", "STANBEYOND Spark gameplay", 0)
            .map_err(|e| err("create action set", e))?;
        let left_path = instance
            .string_to_path("/user/hand/left")
            .map_err(|e| err("left hand path", e))?;
        let right_path = instance
            .string_to_path("/user/hand/right")
            .map_err(|e| err("right hand path", e))?;
        let hands = [left_path, right_path];
        let pose = set
            .create_action::<xr::Posef>("grip_pose", "Grip pose", &hands)
            .map_err(|e| err("grip pose action", e))?;
        let trigger = set
            .create_action::<f32>("trigger", "Trigger value", &hands)
            .map_err(|e| err("trigger action", e))?;
        let squeeze = set
            .create_action::<f32>("squeeze", "Squeeze value", &hands)
            .map_err(|e| err("squeeze action", e))?;
        let thumbstick = set
            .create_action::<xr::Vector2f>("thumbstick", "Thumbstick", &hands)
            .map_err(|e| err("thumbstick action", e))?;
        let thumbstick_click = set
            .create_action::<bool>("thumbstick_click", "Thumbstick click", &hands)
            .map_err(|e| err("thumbstick click action", e))?;
        let button_ax = set
            .create_action::<bool>("button_ax", "X / A button", &hands)
            .map_err(|e| err("X/A action", e))?;
        let button_by = set
            .create_action::<bool>("button_by", "Y / B button", &hands)
            .map_err(|e| err("Y/B action", e))?;
        let menu = set
            .create_action::<bool>("menu", "Menu button", &hands)
            .map_err(|e| err("menu action", e))?;
        let haptic = set
            .create_action::<xr::Haptic>("haptic", "Haptic output", &hands)
            .map_err(|e| err("haptic action", e))?;
        // Suggested bindings, per profile. Each profile only
        // accepts the paths it defines — one bad path fails the
        // WHOLE suggestion for that profile (Monado reports
        // ERROR_PATH_UNSUPPORTED), so every profile gets its own
        // list, not a shared one:
        // - simple_controller has no trigger/squeeze/thumbstick
        //   at all (select + menu clicks only); pose + menu +
        //   haptic bind.
        // - touch_controller has menu on the LEFT only.
        // - vive_controller has no squeeze; the thumbstick is
        //   the trackpad.
        // - index_controller uses A/B on BOTH hands (no X/Y);
        //   its system button stands in for menu.
        // - motion_controller (WMR) has no squeeze and no A/B.
        // A profile whose full list is refused falls back to
        // pose + haptic only, so a wrong guess costs the extra
        // inputs, never the pose. A profile the runtime does
        // not know is skipped, never fatal.
        let mut bound: Vec<&'static str> = Vec::new();
        for (name, profile_path) in INTERACTION_PROFILES {
            let profile = match instance.string_to_path(profile_path) {
                Ok(p) => p,
                Err(_) => continue,
            };
            let full = bindings_for_profile(
                instance,
                name,
                &pose,
                &trigger,
                &squeeze,
                &thumbstick,
                &thumbstick_click,
                &button_ax,
                &button_by,
                &menu,
                &haptic,
            );
            let attempt = |bindings: &[xr::Binding<'_>]| {
                instance.suggest_interaction_profile_bindings(profile, bindings)
            };
            let bound_it = match full {
                Ok(list) if attempt(&list).is_ok() => true,
                _ => {
                    // Fallback: pose + haptic only.
                    let minimal = minimal_bindings(instance, &pose, &haptic);
                    match minimal {
                        Ok(list) => attempt(&list).is_ok(),
                        Err(_) => false,
                    }
                }
            };
            if bound_it {
                bound.push(name);
            }
        }
        // Grip-pose action spaces, one per hand.
        let left_space = pose
            .create_space(session.clone(), left_path, xr::Posef::IDENTITY)
            .map_err(|e| err("left grip space", e))?;
        let right_space = pose
            .create_space(session.clone(), right_path, xr::Posef::IDENTITY)
            .map_err(|e| err("right grip space", e))?;
        session
            .attach_action_sets(&[&set])
            .map_err(|e| err("attach action sets", e))?;
        Ok((
            ControllerActions {
                set,
                pose,
                trigger,
                squeeze,
                thumbstick,
                thumbstick_click,
                button_ax,
                button_by,
                menu,
                haptic,
                left_space,
                right_space,
                left_path,
                right_path,
            },
            bound,
        ))
    }

    /// Read both controllers' states for one frame. Syncs the
    /// action set first; any failure degrades to `Lost`
    /// controllers with the reason recorded (first failure only)
    /// in `error_out` (input is best-effort — a failed sync
    /// must not fail a frame whose head tracking is fine).
    fn query_controllers(
        live: &LiveSession,
        actions: &ControllerActions,
        predicted_time: xr::Time,
        error_out: &mut Option<String>,
    ) -> [ControllerState; 2] {
        if let Err(e) = live
            .session
            .sync_actions(&[xr::ActiveActionSet::new(&actions.set)])
        {
            if error_out.is_none() {
                *error_out = Some(format!("sync controller actions: {e:?}"));
            }
            return [lost_controller(Hand::Left), lost_controller(Hand::Right)];
        }
        let mut out = [lost_controller(Hand::Left), lost_controller(Hand::Right)];
        for (i, hand) in [Hand::Left, Hand::Right].iter().enumerate() {
            let (path, space) = match hand {
                Hand::Left => (actions.left_path, &actions.left_space),
                Hand::Right => (actions.right_path, &actions.right_space),
            };
            out[i] =
                query_one_controller(live, actions, path, space, predicted_time, *hand, error_out);
        }
        out
    }

    fn lost_controller(hand: Hand) -> ControllerState {
        ControllerState {
            hand,
            pose: Pose::identity(),
            tracking: TrackingState::Lost,
            trigger: 0.0,
            grip: 0.0,
            thumbstick: [0.0, 0.0],
            buttons: 0,
        }
    }

    /// Read one controller's state. A failed query for one
    /// input zeroes that input (and records the first failure
    /// in `error_out`); a failed pose query loses that hand only.
    #[allow(clippy::too_many_arguments)]
    fn query_one_controller(
        live: &LiveSession,
        actions: &ControllerActions,
        path: xr::Path,
        space: &xr::Space,
        predicted_time: xr::Time,
        hand: Hand,
        error_out: &mut Option<String>,
    ) -> ControllerState {
        let mut state = lost_controller(hand);
        // Pose: active + located against the reference space.
        match actions.pose.is_active(&live.session, path) {
            Ok(true) => match space.locate(&live.space, predicted_time) {
                Ok(loc) => {
                    let flags = loc.location_flags;
                    let pos_valid = flags.contains(xr::SpaceLocationFlags::POSITION_VALID);
                    let ori_valid = flags.contains(xr::SpaceLocationFlags::ORIENTATION_VALID);
                    state.tracking = if pos_valid && ori_valid {
                        TrackingState::Valid
                    } else if ori_valid {
                        TrackingState::Limited
                    } else {
                        TrackingState::Lost
                    };
                    if state.tracking != TrackingState::Lost {
                        state.pose = Pose::new(
                            [
                                loc.pose.position.x,
                                loc.pose.position.y,
                                loc.pose.position.z,
                            ],
                            [
                                loc.pose.orientation.x,
                                loc.pose.orientation.y,
                                loc.pose.orientation.z,
                                loc.pose.orientation.w,
                            ],
                        );
                    }
                }
                Err(e) => {
                    if error_out.is_none() {
                        *error_out = Some(format!("locate {hand:?} controller: {e:?}"));
                    }
                }
            },
            Ok(false) => {}
            Err(e) => {
                if error_out.is_none() {
                    *error_out = Some(format!("{hand:?} pose active check: {e:?}"));
                }
            }
        }
        // Scalar / vector inputs: inactive or failed reads as
        // zero (buttons released, stick centred).
        let float_val = |action: &xr::Action<f32>, error_out: &mut Option<String>| -> f32 {
            match action.state(&live.session, path) {
                Ok(s) if s.is_active => s.current_state.clamp(0.0, 1.0),
                Ok(_) => 0.0,
                Err(e) => {
                    if error_out.is_none() {
                        *error_out = Some(format!("{hand:?} float input: {e:?}"));
                    }
                    0.0
                }
            }
        };
        let bool_val = |action: &xr::Action<bool>, error_out: &mut Option<String>| -> bool {
            match action.state(&live.session, path) {
                Ok(s) => s.is_active && s.current_state,
                Err(e) => {
                    if error_out.is_none() {
                        *error_out = Some(format!("{hand:?} button input: {e:?}"));
                    }
                    false
                }
            }
        };
        state.trigger = float_val(&actions.trigger, error_out);
        state.grip = float_val(&actions.squeeze, error_out);
        match actions.thumbstick.state(&live.session, path) {
            Ok(s) if s.is_active => {
                state.thumbstick = [
                    s.current_state.x.clamp(-1.0, 1.0),
                    s.current_state.y.clamp(-1.0, 1.0),
                ];
            }
            Ok(_) => {}
            Err(e) => {
                if error_out.is_none() {
                    *error_out = Some(format!("{hand:?} thumbstick input: {e:?}"));
                }
            }
        }
        let mut buttons = 0u32;
        if state.trigger > 0.9 {
            buttons |= 1 << 0;
        }
        if state.grip > 0.9 {
            buttons |= 1 << 1;
        }
        if bool_val(&actions.thumbstick_click, error_out) {
            buttons |= 1 << 2;
        }
        if bool_val(&actions.button_ax, error_out) {
            buttons |= 1 << 3;
        }
        if bool_val(&actions.button_by, error_out) {
            buttons |= 1 << 4;
        }
        if bool_val(&actions.menu, error_out) {
            buttons |= 1 << 5;
        }
        state.buttons = buttons;
        state
    }

    impl XrRuntimeBackend for OpenXrRuntime {
        fn name(&self) -> &'static str {
            "openxr"
        }

        fn probe(&self) -> RuntimeInfo {
            match self.ensure_instance() {
                Err(VrError::RuntimeUnavailable(reason)) => RuntimeInfo::unavailable(reason),
                Err(e) => RuntimeInfo::unavailable(e.to_string()),
                Ok((instance, system)) => {
                    let props = match instance.properties() {
                        Ok(p) => p,
                        Err(e) => {
                            return RuntimeInfo::unavailable(format!(
                                "could not read runtime properties: {e:?}"
                            ))
                        }
                    };
                    let sys_props = match instance.system_properties(system) {
                        Ok(p) => p,
                        Err(e) => {
                            return RuntimeInfo::unavailable(format!(
                                "could not read system properties: {e:?}"
                            ))
                        }
                    };
                    let views = instance
                        .enumerate_view_configuration_views(
                            system,
                            xr::ViewConfigurationType::PRIMARY_STEREO,
                        )
                        .unwrap_or_default();
                    // The view configuration gives sizes, not
                    // FOV: the runtime only reports FOV on
                    // located views, so the probe reports the
                    // FOV from the first located frame (if a
                    // session has run) and unknown (`None`)
                    // before that — never 0.0.
                    let view_size = views.first().map_or((0, 0), |v| {
                        (
                            v.recommended_image_rect_width,
                            v.recommended_image_rect_height,
                        )
                    });
                    let fov_deg = self.located_fov_deg.get();
                    let tracking = if sys_props.tracking_properties.position_tracking {
                        "position + orientation tracking"
                    } else if sys_props.tracking_properties.orientation_tracking {
                        "orientation-only tracking"
                    } else {
                        "no tracking reported"
                    };
                    RuntimeInfo {
                        available: true,
                        name: props.runtime_name,
                        version: format!("{}", props.runtime_version),
                        reason: Some(format!("system '{}', {}", sys_props.system_name, tracking)),
                        recommended_view_size: view_size,
                        horizontal_fov_deg: fov_deg,
                    }
                }
            }
        }

        fn begin_session(&mut self, config: &VrConfig) -> Result<(), VrError> {
            if self.live.is_some() {
                return Err(VrError::AlreadyRunning);
            }
            let handles = self
                .vulkan_handles
                .ok_or(VrError::GraphicsBindingRequired)?;
            let (instance, system) = self.ensure_instance()?;
            // The runtime must accept the engine's Vulkan device.
            let _reqs = instance
                .graphics_requirements::<xr::Vulkan>(system)
                .map_err(|e| VrError::OpenXr(format!("Vulkan graphics requirements: {e:?}")))?;
            // XR_KHR_vulkan_enable2 requires xrGetVulkanGraphicsDevice2KHR
            // before xrCreateSession — the runtime validates this and
            // refuses the session otherwise. The physical device the
            // renderer created its VkDevice from must be the one the
            // runtime picks for this system.
            let runtime_device =
                unsafe { instance.vulkan_graphics_device(system, handles.instance) }
                    .map_err(|e| VrError::OpenXr(format!("Vulkan graphics device: {e:?}")))?;
            if runtime_device != handles.physical_device {
                return Err(VrError::OpenXr(
                    "the renderer's VkPhysicalDevice is not the one the runtime picked for this system — create the VkDevice from instance.vulkan_graphics_device() instead".into(),
                ));
            }
            let (session, frame_waiter, frame_stream) = unsafe {
                instance.create_session::<xr::Vulkan>(
                    system,
                    &xr::vulkan::SessionCreateInfo {
                        instance: handles.instance,
                        physical_device: handles.physical_device,
                        device: handles.device,
                        queue_family_index: handles.queue_family_index,
                        queue_index: handles.queue_index,
                    },
                )
            }
            .map_err(|e| VrError::OpenXr(format!("create Vulkan session: {e:?}")))?;
            let space_type = match config.reference_space {
                ReferenceSpace::Local => xr::ReferenceSpaceType::LOCAL,
                ReferenceSpace::Stage => xr::ReferenceSpaceType::STAGE,
            };
            let space = session
                .create_reference_space(space_type, xr::sys::Posef::IDENTITY)
                .map_err(|e| VrError::OpenXr(format!("create reference space: {e:?}")))?;
            // Swapchain: one swapchain, two array layers (one per
            // eye), runtime-recommended size scaled by render_scale.
            let views = instance
                .enumerate_view_configuration_views(
                    system,
                    xr::ViewConfigurationType::PRIMARY_STEREO,
                )
                .map_err(|e| VrError::OpenXr(format!("enumerate view configuration: {e:?}")))?;
            let recommended = views
                .first()
                .ok_or_else(|| VrError::OpenXr("runtime reported no stereo views".into()))?;
            let width = ((recommended.recommended_image_rect_width as f32 * config.render_scale)
                as u32)
                .max(64);
            let height = ((recommended.recommended_image_rect_height as f32 * config.render_scale)
                as u32)
                .max(64);
            let formats = session
                .enumerate_swapchain_formats()
                .map_err(|e| VrError::OpenXr(format!("enumerate swapchain formats: {e:?}")))?;
            let format = *formats
                .first()
                .ok_or_else(|| VrError::OpenXr("runtime offered no swapchain formats".into()))?;
            let swapchain = session
                .create_swapchain(&xr::SwapchainCreateInfo {
                    create_flags: xr::SwapchainCreateFlags::EMPTY,
                    usage_flags: xr::SwapchainUsageFlags::COLOR_ATTACHMENT
                        | xr::SwapchainUsageFlags::SAMPLED,
                    format,
                    sample_count: recommended.recommended_swapchain_sample_count,
                    width,
                    height,
                    face_count: 1,
                    array_size: 2,
                    mip_count: 1,
                })
                .map_err(|e| VrError::OpenXr(format!("create swapchain: {e:?}")))?;
            let images = swapchain
                .enumerate_images()
                .map_err(|e| VrError::OpenXr(format!("enumerate swapchain images: {e:?}")))?;
            // Controller actions: created + attached before
            // `begin`. A runtime that refuses action sets does
            // not fail the session — controllers report `Lost`
            // and head tracking still works.
            let actions = match create_controller_actions(&instance, &session) {
                Ok((actions, bound)) => {
                    self.profiles_bound = bound;
                    self.input_error = None;
                    Some(actions)
                }
                Err(e) => {
                    self.input_error = Some(format!("controller action set unavailable: {e}"));
                    self.profiles_bound = Vec::new();
                    None
                }
            };
            // Wait for the runtime to report READY before the
            // session begins; a runtime that never gets there is
            // reported, not hung on. EXITING / STOPPING /
            // LOSS_PENDING before READY end the attempt with
            // the runtime's state, not a timeout.
            let mut buffer = xr::EventDataBuffer::new();
            let mut ready = false;
            for _ in 0..600 {
                match instance.poll_event(&mut buffer) {
                    Ok(Some(xr::Event::SessionStateChanged(ev))) => {
                        let state = ev.state();
                        if state == xr::SessionState::READY {
                            self.last_session_state = Some(state);
                            ready = true;
                            break;
                        }
                        if let Some(terminal) = self.note_session_state(state) {
                            return Err(VrError::OpenXr(format!(
                                "runtime session state {terminal:?} before READY"
                            )));
                        }
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Ok(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
                    Err(e) => return Err(VrError::OpenXr(format!("poll session events: {e:?}"))),
                }
            }
            if !ready {
                return Err(VrError::OpenXr(
                    "runtime did not reach READY state within 6 s".into(),
                ));
            }
            session
                .begin(xr::ViewConfigurationType::PRIMARY_STEREO)
                .map_err(|e| VrError::OpenXr(format!("begin session: {e:?}")))?;
            self.live = Some(LiveSession {
                _instance: instance,
                session,
                frame_waiter,
                frame_stream,
                space,
                swapchain,
                swapchain_images: images,
                view_size: (width, height),
                actions,
            });
            self.frame_index = 0;
            self.config = Some(config.clone());
            Ok(())
        }

        fn end_session(&mut self) {
            if let Some(live) = self.live.take() {
                // Teardown follows the spec order: request exit so
                // the runtime moves to STOPPING, wait for that
                // state, then end the session. Calling `end` while
                // the session is still focused fails with
                // ERROR_SESSION_NOT_STOPPING, so it is never
                // called blind here; if STOPPING never arrives
                // the session is dropped without `end` (the
                // runtime reclaims it) rather than wedging.
                // EXITING is also terminal (the runtime already
                // ended the session) and LOSS_PENDING means the
                // runtime is about to lose it — `end` is
                // attempted for any of the three.
                let _ = live.session.request_exit();
                let mut buffer = xr::EventDataBuffer::new();
                let mut terminal = false;
                for _ in 0..600 {
                    match live._instance.poll_event(&mut buffer) {
                        Ok(Some(xr::Event::SessionStateChanged(ev)))
                            if matches!(
                                ev.state(),
                                xr::SessionState::STOPPING
                                    | xr::SessionState::EXITING
                                    | xr::SessionState::LOSS_PENDING
                            ) =>
                        {
                            self.last_session_state = Some(ev.state());
                            terminal = true;
                            break;
                        }
                        Ok(Some(xr::Event::SessionStateChanged(ev))) => {
                            self.last_session_state = Some(ev.state());
                            std::thread::sleep(std::time::Duration::from_millis(10));
                        }
                        Ok(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
                        Err(_) => break,
                    }
                }
                if terminal {
                    let _ = live.session.end();
                }
            }
            self.config = None;
        }

        fn is_session_running(&self) -> bool {
            self.live.is_some()
        }

        fn install_submitter(
            &mut self,
            submitter: Box<dyn StereoSubmitter>,
        ) -> Result<(), VrError> {
            if self.live.is_some() {
                return Err(VrError::AlreadyRunning);
            }
            self.submitter = Some(submitter);
            Ok(())
        }

        fn install_vulkan_handles(&mut self, handles: VulkanHandles) -> Result<(), VrError> {
            if self.live.is_some() {
                return Err(VrError::AlreadyRunning);
            }
            self.vulkan_handles = Some(handles);
            Ok(())
        }

        fn trigger_haptic(
            &mut self,
            hand: Hand,
            amplitude: f32,
            duration_ms: u32,
        ) -> Result<(), VrError> {
            let Some(live) = self.live.as_ref() else {
                // No live session: nothing to vibrate.
                return Ok(());
            };
            let Some(actions) = live.actions.as_ref() else {
                return Err(VrError::OpenXr(
                    "no controller action set in this session — haptics unavailable".into(),
                ));
            };
            let path = match hand {
                Hand::Left => actions.left_path,
                Hand::Right => actions.right_path,
            };
            let vibration = xr::HapticVibration::new()
                .duration(xr::Duration::from_nanos(duration_ms as i64 * 1_000_000))
                .frequency(0.0)
                .amplitude(amplitude.clamp(0.0, 1.0));
            actions
                .haptic
                .apply_feedback(&live.session, path, &vibration)
                .map_err(|e| VrError::OpenXr(format!("haptic feedback: {e:?}")))
        }

        fn last_input_error(&self) -> Option<String> {
            self.input_error.clone()
        }

        fn bound_interaction_profiles(&self) -> Vec<&'static str> {
            self.profiles_bound.clone()
        }

        fn runtime_session_state(&self) -> Option<&'static str> {
            self.last_session_state.map(|s| match s {
                xr::SessionState::IDLE => "IDLE",
                xr::SessionState::READY => "READY",
                xr::SessionState::SYNCHRONIZED => "SYNCHRONIZED",
                xr::SessionState::VISIBLE => "VISIBLE",
                xr::SessionState::FOCUSED => "FOCUSED",
                xr::SessionState::STOPPING => "STOPPING",
                xr::SessionState::LOSS_PENDING => "LOSS_PENDING",
                xr::SessionState::EXITING => "EXITING",
                _ => "UNKNOWN",
            })
        }

        fn poll_frame(&mut self) -> Result<Option<StereoFrame>, VrError> {
            if self.live.is_none() {
                return Err(VrError::NotRunning);
            }
            // Drain runtime events first: a session that is
            // EXITING / STOPPING / LOSS_PENDING ends the session
            // here, never mid-frame. FOCUSED / VISIBLE / other
            // states are recorded and the frame continues — a
            // focused headset is the normal running state, not
            // an event to act on. The borrow of `live` is
            // dropped before `end_session` runs, so the two
            // never overlap.
            let mut ended_state: Option<xr::SessionState> = None;
            let mut seen_state: Option<xr::SessionState> = None;
            {
                let live = self.live.as_mut().unwrap();
                let mut buffer = xr::EventDataBuffer::new();
                while let Ok(Some(event)) = live._instance.poll_event(&mut buffer) {
                    if let xr::Event::SessionStateChanged(ev) = event {
                        let state = ev.state();
                        seen_state = Some(state);
                        if matches!(
                            state,
                            xr::SessionState::EXITING
                                | xr::SessionState::STOPPING
                                | xr::SessionState::LOSS_PENDING
                        ) {
                            ended_state = Some(state);
                            break;
                        }
                    }
                }
            }
            if let Some(state) = seen_state {
                self.last_session_state = Some(state);
            }
            if let Some(state) = ended_state {
                self.end_session();
                return Err(VrError::OpenXr(format!(
                    "runtime session ended ({state:?})"
                )));
            }
            let Some(live) = self.live.as_mut() else {
                return Err(VrError::NotRunning);
            };
            let mut predicted_display_time = None;
            let (state, image_index) = start_frame_with_image(|command| match command {
                FrameImageCommand::WaitFrame => {
                    let state = live
                        .frame_waiter
                        .wait()
                        .map_err(|e| VrError::OpenXr(format!("wait frame: {e:?}")))?;
                    predicted_display_time = Some(state.predicted_display_time);
                    Ok(FrameImageValue::State(state))
                }
                FrameImageCommand::BeginFrame => live
                    .frame_stream
                    .begin()
                    .map(|_| FrameImageValue::Unit)
                    .map_err(|e| VrError::OpenXr(format!("begin frame: {e:?}"))),
                FrameImageCommand::AcquireImage => live
                    .swapchain
                    .acquire_image()
                    .map(FrameImageValue::Image)
                    .map_err(|e| VrError::OpenXr(format!("acquire swapchain image: {e:?}"))),
                FrameImageCommand::WaitImage => live
                    .swapchain
                    .wait_image(xr::Duration::INFINITE)
                    .map(|_| FrameImageValue::Unit)
                    .map_err(|e| VrError::OpenXr(format!("wait swapchain image: {e:?}"))),
                FrameImageCommand::ReleaseImage => live
                    .swapchain
                    .release_image()
                    .map(|_| FrameImageValue::Unit)
                    .map_err(|e| VrError::OpenXr(format!("release swapchain image: {e:?}"))),
                FrameImageCommand::EndWithoutLayers => {
                    if let Some(time) = predicted_display_time {
                        let _ = live
                            .frame_stream
                            .end(time, xr::EnvironmentBlendMode::OPAQUE, &[]);
                    }
                    Ok(FrameImageValue::Unit)
                }
            })?;
            let outcome: Result<StereoFrame, VrError> = (|| {
                let (flags, views) = live
                    .session
                    .locate_views(
                        xr::ViewConfigurationType::PRIMARY_STEREO,
                        state.predicted_display_time,
                        &live.space,
                    )
                    .map_err(|e| VrError::OpenXr(format!("locate views: {e:?}")))?;
                if views.len() < 2 {
                    return Err(VrError::OpenXr(format!(
                        "runtime located {} views, expected 2",
                        views.len()
                    )));
                }
                let head_tracking = if flags.contains(xr::ViewStateFlags::POSITION_VALID)
                    && flags.contains(xr::ViewStateFlags::ORIENTATION_VALID)
                {
                    TrackingState::Valid
                } else if flags.contains(xr::ViewStateFlags::ORIENTATION_VALID) {
                    TrackingState::Limited
                } else {
                    TrackingState::Lost
                };
                let to_pose = |v: &xr::View| {
                    Pose::new(
                        [v.pose.position.x, v.pose.position.y, v.pose.position.z],
                        [
                            v.pose.orientation.x,
                            v.pose.orientation.y,
                            v.pose.orientation.z,
                            v.pose.orientation.w,
                        ],
                    )
                };
                let to_fov = |v: &xr::View| Fov {
                    left: v.fov.angle_left,
                    right: v.fov.angle_right,
                    up: v.fov.angle_up,
                    down: v.fov.angle_down,
                };
                let left = EyeView {
                    eye: Eye::Left,
                    pose: to_pose(&views[0]),
                    fov: to_fov(&views[0]),
                    recommended_width: live.view_size.0,
                    recommended_height: live.view_size.1,
                };
                let right = EyeView {
                    eye: Eye::Right,
                    pose: to_pose(&views[1]),
                    fov: to_fov(&views[1]),
                    recommended_width: live.view_size.0,
                    recommended_height: live.view_size.1,
                };
                // Head pose: the midpoint of the two eye poses.
                let head = Pose::new(
                    [
                        (left.pose.position[0] + right.pose.position[0]) * 0.5,
                        (left.pose.position[1] + right.pose.position[1]) * 0.5,
                        (left.pose.position[2] + right.pose.position[2]) * 0.5,
                    ],
                    left.pose.orientation,
                );
                // Draw each eye (renderer) or skip drawing when no
                // submitter is installed — the frame still ends,
                // with no layers, so poses keep flowing.
                let policy = frame_render_policy(state.should_render, self.submitter.is_some());
                if policy.draw_eyes {
                    let submitter = self.submitter.as_mut().unwrap();
                    let vk_image = live.swapchain_images[image_index as usize] as *const c_void;
                    submitter.draw_eye(Eye::Left, &left, vk_image, image_index)?;
                    submitter.draw_eye(Eye::Right, &right, vk_image, image_index)?;
                }
                // The runtime reports FOV only on located views:
                // remember it so the probe can report it (before
                // the first frame the probe says "unknown").
                self.located_fov_deg.set(Some(left.fov.horizontal_deg()));
                // Controllers, from the action set. No action set
                // (the runtime refused one) means Lost hands.
                let mut input_error: Option<String> = None;
                let controllers = match &live.actions {
                    Some(actions) => query_controllers(
                        live,
                        actions,
                        state.predicted_display_time,
                        &mut input_error,
                    ),
                    None => [lost_controller(Hand::Left), lost_controller(Hand::Right)],
                };
                if let Some(error) = input_error {
                    self.input_error = Some(error);
                }
                Ok(StereoFrame {
                    frame_index: self.frame_index,
                    predicted_display_time_ns: state.predicted_display_time.as_nanos(),
                    should_render: state.should_render,
                    head,
                    head_tracking,
                    views: StereoViews { left, right },
                    controllers,
                })
            })();
            let frame = match outcome {
                Ok(frame) => frame,
                Err(e) => {
                    // The frame is unusable: release the image and
                    // end it with no layers rather than wedging
                    // the runtime.
                    let _ = live.swapchain.release_image();
                    let _ = live.frame_stream.end(
                        state.predicted_display_time,
                        xr::EnvironmentBlendMode::OPAQUE,
                        &[],
                    );
                    return Err(e);
                }
            };
            if let Err(e) = live.swapchain.release_image() {
                let _ = live.frame_stream.end(
                    state.predicted_display_time,
                    xr::EnvironmentBlendMode::OPAQUE,
                    &[],
                );
                return Err(VrError::OpenXr(format!("release swapchain image: {e:?}")));
            }
            if frame_render_policy(state.should_render, self.submitter.is_some()).submit_projection
            {
                // The layer borrows the per-eye views, so the
                // views must live in named bindings, not in a
                // temporary array.
                let left_view = xr::CompositionLayerProjectionView::new()
                    .pose(frame.views.left.pose.into_xr())
                    .fov(frame.views.left.fov.into_xr())
                    .sub_image(
                        xr::SwapchainSubImage::new()
                            .swapchain(&live.swapchain)
                            .image_array_index(0)
                            .image_rect(xr::Rect2Di {
                                offset: xr::Offset2Di { x: 0, y: 0 },
                                extent: xr::Extent2Di {
                                    width: live.view_size.0 as i32,
                                    height: live.view_size.1 as i32,
                                },
                            }),
                    );
                let right_view = xr::CompositionLayerProjectionView::new()
                    .pose(frame.views.right.pose.into_xr())
                    .fov(frame.views.right.fov.into_xr())
                    .sub_image(
                        xr::SwapchainSubImage::new()
                            .swapchain(&live.swapchain)
                            .image_array_index(1)
                            .image_rect(xr::Rect2Di {
                                offset: xr::Offset2Di { x: 0, y: 0 },
                                extent: xr::Extent2Di {
                                    width: live.view_size.0 as i32,
                                    height: live.view_size.1 as i32,
                                },
                            }),
                    );
                let view_list = [left_view, right_view];
                let layer = xr::CompositionLayerProjection::new()
                    .space(&live.space)
                    .views(&view_list);
                live.frame_stream
                    .end(
                        state.predicted_display_time,
                        xr::EnvironmentBlendMode::OPAQUE,
                        &[&layer],
                    )
                    .map_err(|e| VrError::OpenXr(format!("end frame: {e:?}")))?;
            } else {
                live.frame_stream
                    .end(
                        state.predicted_display_time,
                        xr::EnvironmentBlendMode::OPAQUE,
                        &[],
                    )
                    .map_err(|e| VrError::OpenXr(format!("end frame: {e:?}")))?;
            }
            self.frame_index += 1;
            Ok(Some(frame))
        }
    }

    /// Convert our [`Pose`]/[`Fov`] into the openxr types the
    /// composition layer wants.
    trait IntoXrPose {
        fn into_xr(self) -> xr::Posef;
    }
    impl IntoXrPose for Pose {
        fn into_xr(self) -> xr::Posef {
            xr::Posef {
                orientation: xr::Quaternionf {
                    x: self.orientation[0],
                    y: self.orientation[1],
                    z: self.orientation[2],
                    w: self.orientation[3],
                },
                position: xr::Vector3f {
                    x: self.position[0],
                    y: self.position[1],
                    z: self.position[2],
                },
            }
        }
    }
    trait IntoXrFov {
        fn into_xr(self) -> xr::Fovf;
    }
    impl IntoXrFov for Fov {
        fn into_xr(self) -> xr::Fovf {
            xr::Fovf {
                angle_left: self.left,
                angle_right: self.right,
                angle_up: self.up,
                angle_down: self.down,
            }
        }
    }
}

#[cfg(all(feature = "openxr", not(target_family = "wasm")))]
pub use real::OpenXrRuntime;
