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
//!   × render scale, first runtime-offered colour format).
//! - Frame loop: `poll_frame` waits for and begins the frame,
//!   acquires + waits the swapchain image, locates the
//!   stereo views, hands each eye to the [`StereoSubmitter`]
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
//!   session needs raw `openxr-sys` calls — see
//!   `examples/headless_probe.rs`, which is the emulator probe,
//!   not the shipped path.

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
    }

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
                    let (view_size, fov_deg) = views.first().map_or(((0, 0), 0.0), |v| {
                        (
                            (
                                v.recommended_image_rect_width,
                                v.recommended_image_rect_height,
                            ),
                            0.0,
                        )
                    });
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
            // Wait for the runtime to report READY before the
            // session begins; a runtime that never gets there is
            // reported, not hung on.
            let mut buffer = xr::EventDataBuffer::new();
            let mut ready = false;
            for _ in 0..600 {
                match instance.poll_event(&mut buffer) {
                    Ok(Some(xr::Event::SessionStateChanged(ev))) => {
                        let state = ev.state();
                        if state == xr::SessionState::READY {
                            ready = true;
                            break;
                        }
                        if state == xr::SessionState::EXITING {
                            return Err(VrError::OpenXr(format!(
                                "runtime session state {state:?} before READY"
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
                let _ = live.session.request_exit();
                let mut buffer = xr::EventDataBuffer::new();
                let mut stopping = false;
                for _ in 0..600 {
                    match live._instance.poll_event(&mut buffer) {
                        Ok(Some(xr::Event::SessionStateChanged(ev)))
                            if ev.state() == xr::SessionState::STOPPING =>
                        {
                            stopping = true;
                            break;
                        }
                        Ok(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
                        Err(_) => break,
                    }
                }
                if stopping {
                    let _ = live.session.end();
                }
            }
            self.config = None;
        }

        fn is_session_running(&self) -> bool {
            self.live.is_some()
        }

        fn poll_frame(&mut self) -> Result<Option<StereoFrame>, VrError> {
            if self.live.is_none() {
                return Err(VrError::NotRunning);
            }
            // Drain runtime events first: a session that is
            // EXITING ends the session here, never mid-frame. The
            // borrow of `live` is dropped before `end_session`
            // runs, so the two never overlap.
            let mut ended_state: Option<xr::SessionState> = None;
            {
                let live = self.live.as_mut().unwrap();
                let mut buffer = xr::EventDataBuffer::new();
                while let Ok(Some(event)) = live._instance.poll_event(&mut buffer) {
                    if let xr::Event::SessionStateChanged(ev) = event {
                        let state = ev.state();
                        if state == xr::SessionState::EXITING {
                            ended_state = Some(state);
                            break;
                        }
                    }
                }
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
                Ok(StereoFrame {
                    frame_index: self.frame_index,
                    predicted_display_time_ns: state.predicted_display_time.as_nanos(),
                    should_render: state.should_render,
                    head,
                    head_tracking,
                    views: StereoViews { left, right },
                    controllers: [
                        ControllerState {
                            hand: Hand::Left,
                            pose: Pose::identity(),
                            tracking: TrackingState::Lost,
                            trigger: 0.0,
                            grip: 0.0,
                            thumbstick: [0.0, 0.0],
                            buttons: 0,
                        },
                        ControllerState {
                            hand: Hand::Right,
                            pose: Pose::identity(),
                            tracking: TrackingState::Lost,
                            trigger: 0.0,
                            grip: 0.0,
                            thumbstick: [0.0, 0.0],
                            buttons: 0,
                        },
                    ],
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
