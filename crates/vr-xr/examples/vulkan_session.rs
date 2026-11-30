// Vulkan session proof against a real OpenXR runtime
// (Monado with its null compositor + llvmpipe software Vulkan).
//
// This example exercises the SHIPPED backend path —
// `OpenXrRuntime` + `VrSession` — not a mock: it creates a
// real VkInstance/VkDevice through XR_KHR_vulkan_enable2,
// starts a real session, and polls real frames, printing the
// head pose and per-eye FOVs the runtime locates.
//
// Usage (Monado service must be running headless first):
//   XDG_RUNTIME_DIR=/tmp/xdg XRT_COMPOSITOR_NULL=1 monado-service &
//   cargo run -p vr-xr --example vulkan_session -- 5
//
// Exit code 0 + "SESSION PROOF: ..." means a session ran and
// frames flowed. Any failure prints where it stopped — a
// failure here is a finding, not a crash to hide: with the
// null compositor the runtime may refuse swapchains, in which
// case the session proves nothing about rendering and the
// headless probe (`examples/headless_session.rs`) is the
// fallback. No submitter is installed, so frames end with no
// composition layers — poses flow, nothing is displayed.

use openxr as xr;
use std::ffi::{c_char, c_void, CString};
use vr_xr::openxr_backend::{OpenXrRuntime, VulkanHandles};
use vr_xr::session::{BackendChoice, VrConfig, VrSession};

type PfnGetInstanceProcAddr = xr::sys::platform::VkGetInstanceProcAddr;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let want_frames: u64 = std::env::args()
        .nth(1)
        .and_then(|a| a.parse().ok())
        .unwrap_or(5);

    // --- Vulkan loader (ash) ---------------------------------------
    let ash_entry = unsafe { ash::Entry::load()? };
    // The loader's vkGetInstanceProcAddr, retyped for OpenXR.
    // Both are `extern "system" fn(VkInstance, *const c_char)
    // -> <nullable fn pointer>`; the transmute only bridges the
    // two crates' spellings of the same ABI.
    let pfn: PfnGetInstanceProcAddr = unsafe {
        std::mem::transmute::<ash::vk::PFN_vkGetInstanceProcAddr, PfnGetInstanceProcAddr>(
            ash_entry.static_fn().get_instance_proc_addr,
        )
    };

    // --- OpenXR instance (enable2) ---------------------------------
    let xr_entry = unsafe { xr::Entry::load()? };
    let supported = xr_entry.enumerate_extensions()?;
    println!(
        "khr_vulkan_enable2 supported: {}",
        supported.khr_vulkan_enable2
    );
    let mut extensions = xr::ExtensionSet::default();
    extensions.khr_vulkan_enable2 = true;
    let instance = xr_entry.create_instance(
        &xr::ApplicationInfo {
            application_name: "STANBEYOND Spark",
            application_version: 1,
            engine_name: "STANBEYOND Spark",
            engine_version: 1,
            api_version: xr::sys::Version::new(1, 0, 0),
        },
        &extensions,
        &[],
    )?;
    let props = instance.properties()?;
    println!("runtime: {} {}", props.runtime_name, props.runtime_version);
    let system = instance.system(xr::FormFactor::HEAD_MOUNTED_DISPLAY)?;
    let sys_props = instance.system_properties(system)?;
    println!("system: {}", sys_props.system_name);

    // --- Vulkan instance/device via the runtime --------------------
    let reqs = instance.graphics_requirements::<xr::Vulkan>(system)?;
    println!(
        "Vulkan API required: {}.{}.{} .. {}.{}.{}",
        reqs.min_api_version_supported.major(),
        reqs.min_api_version_supported.minor(),
        reqs.min_api_version_supported.patch(),
        reqs.max_api_version_supported.major(),
        reqs.max_api_version_supported.minor(),
        reqs.max_api_version_supported.patch(),
    );
    let app_name = CString::new("STANBEYOND Spark")?;
    let engine_name = CString::new("STANBEYOND Spark")?;
    let app_info = ash::vk::ApplicationInfo::default()
        .application_name(&app_name)
        .application_version(1)
        .engine_name(&engine_name)
        .engine_version(1)
        .api_version(ash::vk::make_api_version(
            0,
            reqs.min_api_version_supported.major() as u32,
            reqs.min_api_version_supported.minor() as u32,
            0,
        ));
    let create_info = ash::vk::InstanceCreateInfo::default().application_info(&app_info);
    let vk_instance = unsafe {
        instance
            .create_vulkan_instance(system, pfn, &create_info as *const _ as *const c_void)?
            .map_err(|code| format!("xrCreateVulkanInstanceKHR failed: VkResult {code}"))?
    };
    println!("VkInstance created: {:p}", vk_instance);
    let vk_physical = unsafe { instance.vulkan_graphics_device(system, vk_instance)? };
    println!("VkPhysicalDevice picked: {:p}", vk_physical);

    // Graphics queue family (llvmpipe exposes one).
    let ash_instance = unsafe {
        ash::Instance::load(
            ash_entry.static_fn(),
            <ash::vk::Instance as ash::vk::Handle>::from_raw(vk_instance as u64),
        )
    };
    let families = unsafe {
        ash_instance.get_physical_device_queue_family_properties(
            <ash::vk::PhysicalDevice as ash::vk::Handle>::from_raw(vk_physical as u64),
        )
    };
    let queue_family_index = families
        .iter()
        .position(|f| f.queue_flags.contains(ash::vk::QueueFlags::GRAPHICS))
        .ok_or("no graphics queue family")? as u32;
    println!("graphics queue family: {}", queue_family_index);
    let queue_priority = [1.0f32];
    let queue_info = ash::vk::DeviceQueueCreateInfo::default()
        .queue_family_index(queue_family_index)
        .queue_priorities(&queue_priority);
    let device_info =
        ash::vk::DeviceCreateInfo::default().queue_create_infos(std::slice::from_ref(&queue_info));
    let vk_device = unsafe {
        instance
            .create_vulkan_device(
                system,
                pfn,
                vk_physical,
                &device_info as *const _ as *const c_void,
            )?
            .map_err(|code| format!("xrCreateVulkanDeviceKHR failed: VkResult {code}"))?
    };
    println!("VkDevice created: {:p}", vk_device);
    // The OpenXR instance is no longer needed — the Vulkan
    // handles outlive it — and it MUST be dropped here: the
    // loader refuses simultaneous XrInstances, so holding it
    // while the backend probes/starts its own session fails
    // with ERROR_LIMIT_REACHED. (The backend caches exactly one
    // instance of its own; see openxr_backend::OpenXrRuntime.)
    drop(instance);

    // --- The shipped backend, driven through VrSession -------------
    let mut backend = OpenXrRuntime::new();
    backend.set_vulkan_handles(VulkanHandles {
        instance: vk_instance,
        physical_device: vk_physical,
        device: vk_device,
        queue_family_index,
        queue_index: 0,
    });
    let mut session = VrSession::with_backend(
        VrConfig {
            enabled: true,
            backend: BackendChoice::Headset,
            ..VrConfig::default()
        },
        Box::new(backend),
    )?;
    let info = session.probe().clone();
    println!("probe: {}", info.status_line());
    println!(
        "recommended view size: {}x{}",
        info.recommended_view_size.0, info.recommended_view_size.1
    );
    session.start()?;
    println!("session started (backend: {})", session.backend_name());

    // A real scene: the frame loop below drives its camera from
    // the runtime head pose, exactly as the play loop does.
    let mut scene = engine_core::Scene {
        name: "vr-proof".to_string(),
        objects: vec![engine_core::GameObject {
            id: "cam".to_string(),
            name: "Main Camera".to_string(),
            kind: engine_core::ObjectKind::Camera,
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
        }],
        events: vec![],
        active_camera_id: Some("cam".to_string()),
        background: [0.0; 3],
        lighting_quality: Default::default(),
        frame_gen: Default::default(),
    };

    let mut got = 0u64;
    while got < want_frames {
        match session.poll_frame()? {
            Some(frame) => {
                got += 1;
                session.apply_to_scene(&mut scene);
                println!(
                    "frame {}: t={}ns render={} head=({:.3},{:.3},{:.3}) quat=({:.3},{:.3},{:.3},{:.3}) tracking={:?} left_fov=({:.1}..{:.1}deg) right_fov=({:.1}..{:.1}deg)",
                    frame.frame_index,
                    frame.predicted_display_time_ns,
                    frame.should_render,
                    frame.head.position[0],
                    frame.head.position[1],
                    frame.head.position[2],
                    frame.head.orientation[0],
                    frame.head.orientation[1],
                    frame.head.orientation[2],
                    frame.head.orientation[3],
                    frame.head_tracking,
                    frame.views.left.fov.horizontal_deg(),
                    frame.views.left.fov.vertical_deg(),
                    frame.views.right.fov.horizontal_deg(),
                    frame.views.right.fov.vertical_deg(),
                );
            }
            None => {
                println!("no frame due yet, retrying…");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
    session.stop();
    let cam = scene
        .objects
        .iter()
        .find(|o| o.id == "cam")
        .expect("camera object");
    println!(
        "scene camera after {} frames: pos=({:.4},{:.4},{:.4}) rot=({:.4},{:.4},{:.4}) — the runtime head pose is driving the scene camera",
        got, cam.position.x, cam.position.y, cam.position.z, cam.rotation.x, cam.rotation.y, cam.rotation.z
    );
    println!(
        "SESSION PROOF: {} stereo frames flowed from Monado ({} produced, {} tracking-lost); session ended cleanly. NOTE: no submitter was installed, so frames ended with no composition layers — poses proven, display NOT proven.",
        got, session.frames_produced, session.frames_tracking_lost
    );
    // Keep the Vulkan handles alive until here; dropping the
    // ash Instance would destroy the device the session used.
    drop(ash_instance);
    let _ = vk_device;
    let _ = vk_instance;
    let _ = c_char::default();
    Ok(())
}
