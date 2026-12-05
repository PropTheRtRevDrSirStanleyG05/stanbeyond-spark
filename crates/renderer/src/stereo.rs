//! Renderer-side stereo submission for VR/XR (OpenXR).
//!
//! Implements the [`vr_xr::openxr_backend::StereoSubmitter`] trait:
//! draw the current scene for one eye into the swapchain image the
//! OpenXR runtime owns. The runtime hands the renderer a raw
//! `VkImage`; the renderer wraps it as a wgpu HAL external texture
//! (no copy, no ownership transfer) and records the normal scene
//! frame into it with the eye's view/projection matrices.
//!
//! What is real here:
//! * [`Renderer::vulkan_handles`] returns the raw Vulkan handles
//!   (`XR_KHR_vulkan_enable2` needs them) from the wgpu HAL
//!   layer — instance, physical device, device, queue family +
//!   queue index — or `None` when the renderer is not on the
//!   Vulkan backend (e.g. GLES fallback, wasm32).
//! * [`RendererStereoSubmitter::draw_eye`] validates its inputs
//!   (null image, zero size, invalid pose, non-Vulkan backend),
//!   wraps the `VkImage` with `TextureMemory::External` and a
//!   no-op drop callback (dropping the wgpu texture NEVER
//!   destroys the runtime-owned image), draws the scene with the
//!   eye's matrices, and submits on the engine's queue — the
//!   same queue the runtime was given, so submission order
//!   guarantees the draw lands before the runtime releases the
//!   image.
//!
//! What is NOT proven here (honest limits):
//! * No live Monado/headset proof: this VM has no XR runtime
//!   session driving the submitter, so no real stereo frame has
//!   been composited. The code path is compile-checked and its
//!   validation + trait-conformance paths are unit-tested; the
//!   live proof is integration work (Monado headless session +
//!   `StereoSubmitter`, then real hardware).
//! * The swapchain image format is NOT carried by the
//!   `StereoSubmitter` trait, so the submitter must be told it:
//!   [`RendererStereoSubmitter::new`] takes the format (the
//!   backend sets it from the swapchain it created; default
//!   `Rgba8UnormSrgb` when the caller does not know better).
//!   A wrong format is a caller bug the HAL layer cannot detect
//!   — the backend must pass the real swapchain format.
//! * The swapchain image's initial layout is assumed to be
//!   `COLOR_TARGET` (the state a runtime leaves an acquired
//!   image in for rendering). If a runtime hands over an image
//!   in another state, the wrap is still sound (no UB — wgpu
//!   inserts barriers from the declared state) but the frame
//!   may be discarded by validation.
//! * On wasm32 there is no Vulkan HAL at all: `vulkan_handles`
//!   returns `None` and `draw_eye` returns an error.

use crate::math::Mat4;
use crate::Renderer;
use ash::vk::Handle;
use engine_core::Scene;
use std::ffi::c_void;
use std::sync::{Arc, Mutex};
use vr_xr::openxr_backend::{StereoSubmitter, VulkanHandles};
use vr_xr::VrError;
use vr_xr::{Eye, EyeView};

/// The renderer + scene a stereo submitter draws from.
///
/// The scene is shared (`Arc<Mutex<Scene>>`) because the VR
/// backend owns the submitter as a `Box<dyn StereoSubmitter>`
/// (which must be `'static`) while the app keeps stepping physics
/// and syncing positions into the same scene each frame.
pub struct RendererStereoSubmitter {
    renderer: Arc<Renderer>,
    scene: Arc<Mutex<Scene>>,
    format: wgpu::TextureFormat,
}

impl RendererStereoSubmitter {
    /// Build a submitter for `renderer` + the shared `scene`.
    /// `format` must be the OpenXR swapchain's colour format
    /// (see the module docs — the trait does not carry it).
    pub fn new(
        renderer: Arc<Renderer>,
        scene: Arc<Mutex<Scene>>,
        format: wgpu::TextureFormat,
    ) -> Self {
        Self {
            renderer,
            scene,
            format,
        }
    }

    /// The swapchain colour format this submitter wraps images as.
    pub fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    /// Change the swapchain colour format (the backend calls this
    /// when it creates the swapchain, before the first frame).
    pub fn set_format(&mut self, format: wgpu::TextureFormat) {
        self.format = format;
    }
}

impl StereoSubmitter for RendererStereoSubmitter {
    fn draw_eye(
        &mut self,
        eye: Eye,
        view: &EyeView,
        vk_image: *const c_void,
        image_index: u32,
    ) -> Result<(), VrError> {
        let _ = (eye, image_index);
        #[cfg(target_family = "wasm")]
        {
            let _ = (view, vk_image);
            Err(VrError::OpenXr(
                "stereo submission is not available on wasm32 (no Vulkan HAL)".to_string(),
            ))
        }
        #[cfg(not(target_family = "wasm"))]
        {
            self.draw_eye_vulkan(view, vk_image)
        }
    }
}

#[cfg(not(target_family = "wasm"))]
impl RendererStereoSubmitter {
    fn draw_eye_vulkan(&mut self, view: &EyeView, vk_image: *const c_void) -> Result<(), VrError> {
        if vk_image.is_null() {
            return Err(VrError::OpenXr(
                "draw_eye called with a null VkImage".to_string(),
            ));
        }
        if view.recommended_width == 0 || view.recommended_height == 0 {
            return Err(VrError::InvalidSetting(
                "recommended eye size",
                "the runtime reported a zero-sized eye view".to_string(),
            ));
        }
        if !view.pose.is_valid() {
            return Err(VrError::InvalidSetting(
                "eye pose",
                "the eye pose is not a valid rigid pose".to_string(),
            ));
        }
        if self.renderer.adapter_info().backend != wgpu::Backend::Vulkan {
            return Err(VrError::OpenXr(format!(
                "renderer backend is {:?}, not Vulkan — cannot wrap a VkImage",
                self.renderer.adapter_info().backend
            )));
        }
        let width = view.recommended_width;
        let height = view.recommended_height;
        // EyeView matrices are Vulkan clip space (depth 0..1),
        // which is what wgpu expects.
        let view_proj = Mat4(view.view_projection_matrix(0.05, 1000.0));
        let camera_position = view.pose.position;
        let scene = self
            .scene
            .lock()
            .map_err(|_| VrError::OpenXr("stereo scene lock is poisoned".to_string()))?;

        // Wrap the runtime-owned VkImage as a wgpu HAL external
        // texture. `TextureMemory::External` + a no-op drop
        // callback means wgpu never destroys the image (or its
        // memory) when the wgpu Texture is dropped.
        let vk_image = ash::vk::Image::from_raw(vk_image as u64);
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let texture = unsafe {
            let hal_device = self
                .renderer
                .device
                .as_hal::<wgpu::hal::api::Vulkan>()
                .ok_or_else(|| {
                    VrError::OpenXr("wgpu device has no Vulkan HAL device".to_string())
                })?;
            let hal_desc = wgpu::hal::TextureDescriptor {
                label: Some("stereo-eye-image"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.format,
                usage: wgpu::TextureUses::COLOR_TARGET,
                memory_flags: wgpu::hal::MemoryFlags::empty(),
                view_formats: vec![],
            };
            let hal_texture = hal_device.texture_from_raw(
                vk_image,
                &hal_desc,
                Some(Box::new(|| {})),
                wgpu::hal::vulkan::TextureMemory::External,
            );
            self.renderer
                .device
                .create_texture_from_hal::<wgpu::hal::api::Vulkan>(
                    hal_texture,
                    &wgpu::TextureDescriptor {
                        label: Some("stereo-eye"),
                        size,
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: self.format,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                        view_formats: &[],
                    },
                    wgpu::TextureUses::COLOR_TARGET,
                )
        };
        let depth = self
            .renderer
            .device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("stereo-eye-depth"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Depth24Plus,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
        let depth_view = depth.create_view(&wgpu::TextureViewDescriptor::default());
        // The scene pass always writes the motion-vector target:
        // stereo renders each eye with a throwaway velocity
        // texture (VR eyes have no frame-gen history — the
        // neutral context below makes the velocity zero).
        let velocity = self
            .renderer
            .device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("stereo-eye-velocity"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: crate::frame_gen::VELOCITY_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
        let velocity_view = velocity.create_view(&wgpu::TextureViewDescriptor::default());
        let frame_gen = crate::FrameGenFrame::neutral(view_proj);
        // A fresh pipeline set for the swapchain format (the
        // presenter path caches one format; stereo may use
        // another, e.g. Bgra8UnormSrgb from the runtime).
        let pipelines = self.renderer.make_color_pipelines(self.format);
        let mut encoder =
            self.renderer
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("stereo-eye-encoder"),
                });
        let encoded = self
            .renderer
            .encode_scene_frame(
                &mut encoder,
                &texture,
                &texture,
                self.format,
                false,
                &depth_view,
                &velocity_view,
                &scene,
                &frame_gen,
                camera_position,
                &[],
                &[],
                &[],
                false,
                None,
                width,
                height,
                &pipelines,
            )
            .map_err(|e| VrError::OpenXr(format!("stereo eye render failed: {e}")))?;
        let draw_calls = encoded.draw_calls;
        // Submit on the engine queue (the queue the runtime was
        // given via XR_KHR_vulkan_enable2) — submission order on
        // that queue is what orders this draw before the
        // runtime's release of the image. Do NOT present: the
        // runtime owns the image and composites it.
        self.renderer.queue.submit([encoder.finish()]);
        let _ = draw_calls;
        // Dropping `texture` here releases wgpu's wrapper only;
        // the VkImage itself is untouched (External memory +
        // no-op drop callback — see above).
        Ok(())
    }
}

impl Renderer {
    /// Raw Vulkan handles for the OpenXR session
    /// (`XR_KHR_vulkan_enable2`): instance, physical device,
    /// device, and the queue family + queue index the engine
    /// renders on. `None` when the renderer is not on the Vulkan
    /// backend (GLES fallback, wasm32) — the VR session then
    /// reports the graphics binding as unavailable instead of
    /// receiving bogus handles. The pointers stay valid while
    /// this renderer lives; the renderer must outlive the XR
    /// session.
    pub fn vulkan_handles(&self) -> Option<VulkanHandles> {
        #[cfg(target_family = "wasm")]
        {
            return None;
        }
        #[cfg(not(target_family = "wasm"))]
        {
            if self.adapter_info.backend != wgpu::Backend::Vulkan {
                return None;
            }
            // SAFETY: as_hal only hands out references to HAL
            // objects this renderer owns, and the raw handles are
            // copied out as plain integers — nothing is moved or
            // freed. The renderer owns the instance/adapter/device
            // for its whole lifetime.
            let instance = unsafe { self.instance.as_hal::<wgpu::hal::api::Vulkan>() }?;
            let adapter = unsafe { self.adapter.as_hal::<wgpu::hal::api::Vulkan>() }?;
            let device = unsafe { self.device.as_hal::<wgpu::hal::api::Vulkan>() }?;
            let instance_ptr = instance.shared_instance().raw_instance().handle().as_raw() as usize
                as *const c_void;
            let physical_ptr = adapter.raw_physical_device().as_raw() as usize as *const c_void;
            let device_ptr = device.raw_device().handle().as_raw() as usize as *const c_void;
            Some(VulkanHandles {
                instance: instance_ptr,
                physical_device: physical_ptr,
                device: device_ptr,
                queue_family_index: device.queue_family_index(),
                queue_index: device.queue_index(),
            })
        }
    }

    /// Build a [`RendererStereoSubmitter`] that draws the shared
    /// `scene` into the runtime's swapchain images. `format` must
    /// be the swapchain's colour format. The submitter holds an
    /// `Arc` to this renderer, so the renderer must be
    /// `Arc`-owned by the caller (see the module docs).
    pub fn stereo_submitter(
        renderer: Arc<Self>,
        scene: Arc<Mutex<Scene>>,
        format: wgpu::TextureFormat,
    ) -> RendererStereoSubmitter {
        RendererStereoSubmitter::new(renderer, scene, format)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vr_xr::views::Fov;

    /// A recording mock submitter: the shape the VR backend's
    /// frame loop drives (one `draw_eye` per eye, per frame).
    struct MockStereoSubmitter {
        calls: Vec<(Eye, u32)>,
    }

    impl MockStereoSubmitter {
        fn new() -> Self {
            Self { calls: Vec::new() }
        }
    }

    impl StereoSubmitter for MockStereoSubmitter {
        fn draw_eye(
            &mut self,
            eye: Eye,
            _view: &EyeView,
            vk_image: *const c_void,
            image_index: u32,
        ) -> Result<(), VrError> {
            if vk_image.is_null() {
                return Err(VrError::OpenXr("null image".to_string()));
            }
            self.calls.push((eye, image_index));
            Ok(())
        }
    }

    fn assert_is_submitter<T: StereoSubmitter>(_: &T) {}

    fn eye_view(eye: Eye) -> EyeView {
        EyeView {
            eye,
            pose: vr_xr::Pose::identity(),
            fov: Fov::symmetric(std::f32::consts::FRAC_PI_4),
            recommended_width: 128,
            recommended_height: 128,
        }
    }

    #[test]
    fn mock_submitter_records_both_eyes_in_backend_order() {
        // Simulates the backend frame loop: left then right, one
        // swapchain image index each.
        let mut mock = MockStereoSubmitter::new();
        let left = eye_view(Eye::Left);
        let right = eye_view(Eye::Right);
        let fake_image = 0x1000 as *const c_void;
        mock.draw_eye(Eye::Left, &left, fake_image, 0).unwrap();
        mock.draw_eye(Eye::Right, &right, fake_image, 1).unwrap();
        assert_eq!(
            mock.calls,
            vec![(Eye::Left, 0), (Eye::Right, 1)],
            "both eyes must be submitted, in order"
        );
        assert!(mock
            .draw_eye(Eye::Left, &left, std::ptr::null(), 0)
            .is_err());
    }

    #[test]
    fn renderer_stereo_submitter_conforms_to_the_trait() {
        let renderer = Arc::new(Renderer::new().unwrap());
        let scene = Arc::new(Mutex::new(Scene {
            name: "Blank".to_string(),
            objects: vec![],
            events: vec![],
            active_camera_id: None,
            background: [0.0, 0.0, 0.0],
            lighting_quality: engine_core::QualityMode::Auto,
            frame_gen: engine_core::FrameGenMode::Auto,
            respawn_point: None,
        }));
        let submitter = Renderer::stereo_submitter(
            Arc::clone(&renderer),
            Arc::clone(&scene),
            wgpu::TextureFormat::Rgba8UnormSrgb,
        );
        // Compile-time trait conformance: the renderer-side
        // submitter IS a StereoSubmitter the backend can box.
        assert_is_submitter(&submitter);
        assert_eq!(submitter.format(), wgpu::TextureFormat::Rgba8UnormSrgb);
    }

    #[test]
    fn renderer_stereo_submitter_rejects_a_null_image_without_touching_hal() {
        let renderer = Arc::new(Renderer::new().unwrap());
        let scene = Arc::new(Mutex::new(Scene {
            name: "Blank".to_string(),
            objects: vec![],
            events: vec![],
            active_camera_id: None,
            background: [0.0, 0.0, 0.0],
            lighting_quality: engine_core::QualityMode::Auto,
            frame_gen: engine_core::FrameGenMode::Auto,
            respawn_point: None,
        }));
        let mut submitter = Renderer::stereo_submitter(
            Arc::clone(&renderer),
            Arc::clone(&scene),
            wgpu::TextureFormat::Rgba8UnormSrgb,
        );
        let view = eye_view(Eye::Left);
        let err = submitter
            .draw_eye(Eye::Left, &view, std::ptr::null(), 0)
            .unwrap_err();
        assert!(
            err.to_string().contains("null VkImage"),
            "error must name the fault: {err}"
        );
    }

    #[test]
    fn renderer_stereo_submitter_rejects_a_zero_sized_eye_view() {
        let renderer = Arc::new(Renderer::new().unwrap());
        let scene = Arc::new(Mutex::new(Scene {
            name: "Blank".to_string(),
            objects: vec![],
            events: vec![],
            active_camera_id: None,
            background: [0.0, 0.0, 0.0],
            lighting_quality: engine_core::QualityMode::Auto,
            frame_gen: engine_core::FrameGenMode::Auto,
            respawn_point: None,
        }));
        let mut submitter = Renderer::stereo_submitter(
            Arc::clone(&renderer),
            Arc::clone(&scene),
            wgpu::TextureFormat::Rgba8UnormSrgb,
        );
        let mut view = eye_view(Eye::Right);
        view.recommended_width = 0;
        let err = submitter
            .draw_eye(Eye::Right, &view, 0x1000 as *const c_void, 0)
            .unwrap_err();
        assert!(
            err.to_string().contains("zero-sized"),
            "error must name the fault: {err}"
        );
    }

    #[test]
    fn vulkan_handles_are_present_on_the_vulkan_backend() {
        let renderer = Renderer::new().unwrap();
        // This VM runs llvmpipe over Vulkan, so handles exist.
        // (On a GLES fallback or wasm32 this is None by design.)
        if renderer.adapter_info().backend == wgpu::Backend::Vulkan {
            let handles = renderer
                .vulkan_handles()
                .expect("Vulkan backend must supply handles");
            assert!(!handles.instance.is_null(), "instance handle");
            assert!(!handles.physical_device.is_null(), "physical device");
            assert!(!handles.device.is_null(), "device handle");
            let _ = handles.queue_family_index;
            let _ = handles.queue_index;
        } else {
            assert!(renderer.vulkan_handles().is_none());
        }
    }
}
