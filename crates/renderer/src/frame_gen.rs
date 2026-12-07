//! Frame generation — AMD FSR and NVIDIA DLSS (v0.1: scaffolded).
//!
//! The engine auto-detects the GPU vendor + capability
//! renderer-side and offers the applicable option(s) in the
//! frame-gen dropdown (Off / AMD FSR Frame Gen / NVIDIA DLSS Frame
//! Gen / Auto), the same setting in the editor and in exported
//! games. Resolution is [`engine_core::frame_gen_for_mode`]: Auto
//! prefers DLSS on NVIDIA RTX, else FSR where supported, else off
//! (`None` = render normally, never an error). A forced mode without
//! support returns `None` — the engine never fakes frame gen.
//!
//! ## DLSS is selectable; activation is where hardware is proven
//! `dlss_supported` in [`detect_capabilities`] means the DLSS
//! plumbing is complete and the mode is selectable — it does NOT
//! claim an RTX GPU is present. Selecting DLSS (or Auto resolving
//! to it) runs the activation state machine in
//! [`crate::dlss::DlssSession`] — NGX init, feature requirements,
//! feature creation, then per-frame evaluate — and on ANY failure
//! the session returns a clear error naming the step, the renderer
//! records it in [`Renderer::dlss_error`](crate::Renderer::dlss_error),
//! and frame generation falls back to Off (or FSR when the mode is
//! Auto and FSR is proven). Hardware absence is an activation-time
//! failure, not a capability lie: the dropdown never gates DLSS off.
//!
//! ## What is real in v0.1
//! * Vendor detection from the wgpu adapter info (PCI vendor id,
//!   with a name fallback) — [`vendor_from_id`].
//! * Capability plumbing: [`FrameGenCapability`] detection,
//!   [`FrameGenState::effective`] resolution, the dropdown values
//!   (see the editor's `FRAME_GEN_MODE_OPTIONS`), and the
//!   scene-level `Scene.frame_gen` setting. Proven by the tests in
//!   this module.
//!
//! ## What is stubbed (honest status)
//! * **AMD FSR Frame Generation — PIPELINE WIRED (Vulkan only).**
//!   The real FSR 3 shaders are vendored — FidelityFX SDK 2.4.0,
//!   commit `7539ae8b6568ad29ed78a753404351daf3b5cca7`, MIT, in
//!   `vendor/fidelityfx/` (see `VENDORED.md` there) — all 37 HLSL
//!   compute passes compile to SPIR-V with DXC 1.8.2505.1 and all 37
//!   pass `spirv-val`. Of the 37, 19 load through naga 30 on a
//!   device that requests `MEMORY_DECORATION_COHERENT` (see
//!   [`FSR3_WGPU_LOADABLE_PASSES`]); 7 more load after the
//!   word-level patches in `vendor/fidelityfx/spv-patched/` (see
//!   [`FSR3_PATCHED_PASSES`]); the remaining 11 — image atomics,
//!   which naga cannot represent at all — load via
//!   `Device::create_shader_module_passthrough` on Vulkan behind
//!   the `PASSTHROUGH_SHADERS` feature (see
//!   [`FSR3_PASSTHROUGH_PASSES`]). All 37 passes are therefore
//!   loadable on a feature-enabled Vulkan device, and the
//!   construction-time probe ([`probe_fsr_support`]) proves it by
//!   creating every one of the 17 pipeline passes (optical flow +
//!   11 frame-interpolation passes, minus the debug view) on the
//!   actual device; `fsr_supported` is `true` exactly then, and
//!   `false` everywhere else (non-Vulkan backends, adapters
//!   without the required features) — never a crash. What is
//!   NOT done yet: the `FsrPipeline` module that wires those
//!   passes into the dispatch chain, consumes
//!   [`FsrFrameInputs`], and produces interpolated frames —
//!   and the lavapipe proof run and the numerical A/B
//!   validation of the `-FLT_MAX` / Elect→lane-0
//!   substitutions. Until that module lands, selecting FSR
//!   resolves in the dropdown but generates no frames; the
//!   remaining gaps are the pipeline module itself and then
//!   swapchain pacing / presentation (see
//!   [`FSR3_MISSING_INPUTS`]). What changed since v0.1: the real
//!   FSR 3 shaders ARE now vendored and every one of the 37
//!   loads on a feature-enabled device; exactly ONE real FSR 3
//!   pass was driven end to end before:
//!   [`Renderer::fsr_optical_flow_prepare_luma`](crate::Renderer::fsr_optical_flow_prepare_luma)
//!   (optical-flow prepare-luma), whose only input is the current
//!   colour frame. The frame-gen **inputs** exist too: every render
//!   produces them ([`FrameGenInputs`], via
//!   [`Renderer::frame_gen_inputs`](crate::Renderer::frame_gen_inputs))
//!   — game motion vectors, current + previous depth, HUD-less
//!   colour, exposure, and camera jitter, all computed from real
//!   scene/render state — and [`FsrFrameInputs::from_frame_gen_inputs`]
//!   adapts them to the pipeline's consumption interface. The
//!   generic interpolation pass below is NOT FSR and is never
//!   labelled as such.
//! * **NVIDIA DLSS Frame Generation is selectable and wired.**
//!   `dlss_supported` is `true` on desktop Windows/Linux x86_64
//!   (the platforms NGX ships for) — see
//!   [`detect_capabilities`]. The NGX runtime is vendored
//!   (`vendor/dlss/`, SDK 310.9.16) and dynamically loadable (see
//!   [`crate::dlss`]); selecting DLSS runs the full activation
//!   path — driver NGX core init (project id), feature
//!   requirements, feature creation, per-frame evaluate driven by
//!   [`FrameGenInputs::to_dlss_inputs`] — and any failure falls
//!   back to Off with a clear, named error (see
//!   [`crate::dlss::DlssError`]). What is NOT proven in this VM:
//!   no RTX GPU here, so the evaluate path itself has only ever
//!   run as far as the clean activation failure on lavapipe. The
//!   renderer-side inputs DLSS-G needs are produced by every
//!   render: [`FrameGenInputs`] carries the motion vectors, depth,
//!   HUD-less colour, jitter, and frame time its evaluate call
//!   consumes.
//! * **Generic frame interpolation (real, NOT FSR):** a
//!   clearly-labelled generic pass blends the previous and
//!   current frames ([`interpolate_frames_cpu`] on the CPU,
//!   `Renderer::interpolate_frames_gpu` as a wgpu compute pass
//!   over [`INTERP_SHADER`]). It is motion-agnostic blending —
//!   it does not do optical flow or motion-vector warping — and
//!   it is exposed as its own renderer capability, never as an
//!   FSR/DLSS mode.
//! * **Per-vendor, per-platform status:** desktop Windows/Linux
//!   x86_64 — detection works, DLSS is selectable and activates on
//!   an RTX GPU (activation fails cleanly with a named error
//!   elsewhere, e.g. lavapipe in this VM); FSR stays off
//!   (`fsr_supported` is false). Android / HTML — off (no frame
//!   gen; the fallback is plain rendering). The generic
//!   interpolation pass runs anywhere the wgpu compute path
//!   runs, including this VM's llvmpipe.

use crate::dlss::DlssStatus;
use engine_core::{frame_gen_for_mode, FrameGenCapability, FrameGenMode, GpuVendor};

/// PCI vendor ids (from the wgpu adapter info).
pub const PCI_VENDOR_AMD: u32 = 0x1002;
pub const PCI_VENDOR_NVIDIA: u32 = 0x10DE;
pub const PCI_VENDOR_INTEL: u32 = 0x8086;

/// Detect the GPU vendor from the wgpu adapter info: PCI vendor id
/// first, adapter name as a fallback (some software adapters report
/// vendor id 0). Unknown ids + unrecognised names -> `Other` (or
/// `Unknown` when the id is 0 and the name says nothing).
pub fn vendor_from_id(vendor: u32, name: &str) -> GpuVendor {
    match vendor {
        PCI_VENDOR_AMD => GpuVendor::Amd,
        PCI_VENDOR_NVIDIA => GpuVendor::Nvidia,
        PCI_VENDOR_INTEL => GpuVendor::Intel,
        _ => {
            let lower = name.to_ascii_lowercase();
            if lower.contains("amd") || lower.contains("radeon") {
                GpuVendor::Amd
            } else if lower.contains("nvidia") || lower.contains("geforce") || lower.contains("rtx")
            {
                GpuVendor::Nvidia
            } else if lower.contains("intel") {
                GpuVendor::Intel
            } else if vendor == 0 {
                GpuVendor::Unknown
            } else {
                GpuVendor::Other
            }
        }
    }
}

/// What the construction-time FSR probe found on this device.
///
/// `pipeline_ready` is `true` exactly when every one of the 17
/// passes of the frame-interpolation + optical-flow chain could be
/// created as a wgpu shader module on the actual device — the 4
/// naga-loadable originals, the 7 patched passes, and the 6
/// passthrough passes (the 18th vendored FI/OF pass, the
/// frame-interpolation debug view, is not part of the chain). Anything else leaves FSR honestly off with
/// the reason in `unavailable_reasons` (never a crash, never a
/// faked mode). The individual feature flags record WHY: `subgroup`
/// gates the quad/elect patched passes, `coherent` gates the
/// setup pass's unpatched original (the patched copy loads without
/// it), `passthrough` + `vulkan` gate the image-atomic passes.
#[derive(Debug, Clone)]
pub struct FsrSupport {
    pub pipeline_ready: bool,
    pub subgroup: bool,
    pub coherent: bool,
    pub passthrough: bool,
    pub vulkan: bool,
    pub unavailable_reasons: Vec<String>,
}

impl FsrSupport {
    /// FSR is unavailable for the given reasons (no device probe
    /// ran — e.g. the adapter is not Vulkan at all).
    pub fn unavailable(reasons: &[&str]) -> Self {
        Self {
            pipeline_ready: false,
            subgroup: false,
            coherent: false,
            passthrough: false,
            vulkan: false,
            unavailable_reasons: reasons.iter().map(|r| r.to_string()).collect(),
        }
    }
}

/// Probe whether the full FSR 3 frame-interpolation chain can run
/// on `device`: create every one of the 17 pipeline passes (naga
/// path for the loadable originals + patched passes, passthrough
/// path for the atomic passes) and record which fail. Module
/// creation runs under `catch_unwind` because `create_shader_module`
/// panics on SPIR-V naga rejects. The created modules are dropped
/// again — this is a capability probe, not pipeline construction
/// (the `FsrPipeline` module that will build them is not written yet).
///
/// `vulkan` must be `true` only when the device's backend is
/// Vulkan: passthrough shaders are SPIR-V-only here, so the atomic
/// passes cannot load on any other backend even if the feature flag
/// were advertised there.
pub fn probe_fsr_support(device: &wgpu::Device, vulkan: bool) -> FsrSupport {
    let features = device.features();
    let subgroup = features.contains(wgpu::Features::SUBGROUP);
    let coherent = features.contains(wgpu::Features::MEMORY_DECORATION_COHERENT);
    let passthrough = features.contains(wgpu::Features::PASSTHROUGH_SHADERS);
    let mut reasons: Vec<String> = Vec::new();
    if !vulkan {
        reasons.push("backend is not Vulkan (passthrough shaders are SPIR-V-only here)".into());
    }
    if !subgroup {
        reasons.push("device lacks SUBGROUP (quad/elect patched passes cannot load)".into());
    }
    if !passthrough || !vulkan {
        reasons.push(
            "device lacks PASSTHROUGH_SHADERS on Vulkan (image-atomic passes cannot load)".into(),
        );
    }
    // The 17 pipeline passes: 4 naga-loadable originals + 7 patched
    // + 6 passthrough. (The frame-interpolation debug view is the
    // 18th vendored FI/OF pass but is not part of the chain.)
    const PIPELINE_NAGA: &[&str] = &[
        "ffx_frameinterpolation_disocclusion_mask_pass",
        "ffx_opticalflow_prepare_luma_pass",
        "ffx_opticalflow_filter_optical_flow_pass_v5",
        "ffx_opticalflow_scale_optical_flow_advanced_pass_v5",
    ];
    let mut failed: Vec<String> = Vec::new();
    let loads = |name: &str| -> bool {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            fsr3_shader_module(device, name)
        }))
        .map(|m| m.is_some())
        .unwrap_or(false)
    };
    let loads_patched = |name: &str| -> bool {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            fsr3_patched_shader_module(device, name)
        }))
        .map(|m| m.is_some())
        .unwrap_or(false)
    };
    let loads_passthrough = |name: &str| -> bool {
        if !vulkan || !passthrough {
            return false;
        }
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            fsr3_passthrough_shader_module(device, name)
        }))
        .map(|m| m.is_some())
        .unwrap_or(false)
    };
    for name in PIPELINE_NAGA {
        if !loads(name) {
            failed.push(format!("{name}: naga path failed"));
        }
    }
    // All 8 patched passes must load, including the FSR 2
    // tcr_autogen pass: it belongs to the upscaler, not the
    // interpolation chain, but a patched pass that fails to load
    // means the patched set itself is broken.
    for name in FSR3_PATCHED_PASSES {
        if !loads_patched(name) {
            failed.push(format!("{name}: patched naga path failed"));
        }
    }
    for name in FSR3_PIPELINE_PASSTHROUGH_PASSES {
        if !loads_passthrough(name) {
            failed.push(format!("{name}: passthrough path failed"));
        }
    }
    if !failed.is_empty() {
        reasons.extend(failed);
    }
    FsrSupport {
        pipeline_ready: reasons.is_empty(),
        subgroup,
        coherent,
        passthrough,
        vulkan,
        unavailable_reasons: reasons,
    }
}

/// Detect frame-generation capability from the wgpu adapter info
/// plus the construction-time FSR probe.
///
/// `fsr_supported` is `true` exactly when the probe
/// ([`probe_fsr_support`]) could create every pipeline pass on the
/// actual device. `dlss_supported` is `true` on desktop
/// Windows/Linux x86_64 — the platforms the NGX driver core ships
/// for — and `false` elsewhere. "Supported" here means the DLSS
/// plumbing is complete and the mode is selectable; it does NOT
/// claim an RTX GPU is present. Hardware absence is proven at
/// activation time
/// ([`crate::dlss::DlssSession::activate`]): on a machine without
/// an NVIDIA GPU, or without the NGX runtime, activation fails
/// with a clear named error and frame generation falls back to
/// Off — the dropdown never gates DLSS off. The vendor is real
/// and drives the Auto preference order. The DLSS runtime probe
/// lives separately in [`DlssStatus`] (see
/// [`crate::dlss::probe_dlss`]) and is surfaced through
/// [`frame_gen_options`], not through this capability struct.
pub fn detect_capabilities(info: &wgpu::AdapterInfo, fsr: &FsrSupport) -> FrameGenCapability {
    FrameGenCapability {
        vendor: vendor_from_id(info.vendor, &info.name),
        fsr_supported: fsr.pipeline_ready,
        // NGX ships a driver core only for desktop Windows/Linux
        // x86_64. The vendor does NOT gate this: an NVIDIA adapter
        // on another platform still cannot run NGX, and a
        // non-NVIDIA adapter on desktop x86_64 is an
        // activation-time failure (clear error + fallback), not a
        // reason to hide the mode.
        dlss_supported: cfg!(all(any(target_os = "windows", target_os = "linux"), target_arch = "x86_64")),
    }
}

/// One frame-gen dropdown option as the renderer reports it to
/// the editor: the mode value, the label the UI shows, whether
/// the mode can actually run on this hardware/build, and why not
/// when it cannot. The editor reads
/// [`Renderer::frame_gen_options`](crate::Renderer::frame_gen_options)
/// and must label `supported == false` options as unsupported /
/// disabled instead of offering them as working modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameGenOption {
    pub mode: FrameGenMode,
    pub label: &'static str,
    pub supported: bool,
    pub note: &'static str,
}

/// Capability-aware frame-gen dropdown options for `caps`.
/// `Off` always works. `Auto` is selectable and resolves to DLSS
/// when activation succeeds, else FSR if proven, else Off.
/// `Fsr` is supported exactly when the construction-time probe
/// found the full pipeline loadable (`caps.fsr_supported`) — on
/// this VM's lavapipe that is true. That reports pass
/// loadability only: the `FsrPipeline` module that would
/// actually dispatch the chain and generate frames is not built
/// yet (see [`FSR3_MISSING_INPUTS`]), so selecting FSR resolves
/// but generates nothing until it lands — the note says so.
/// On adapters without the required features FSR is labelled
/// unsupported and must be shown disabled. `Dlss` is
/// selectable wherever `caps.dlss_supported` is true (desktop
/// Windows/Linux x86_64): selecting it is not a promise the
/// hardware can run it — the activation state machine proves that
/// at runtime and falls back with a clear error when it cannot.
/// The DLSS label is plain; its note carries the real NGX probe
/// status (`dlss`).
pub fn frame_gen_options(caps: FrameGenCapability, dlss: DlssStatus) -> Vec<FrameGenOption> {
    let dlss_note: &'static str = match dlss {
        DlssStatus::Ready => "DLSS frame generation is active.",
        DlssStatus::LibraryLoaded => {
            "NGX DLSS-G runtime (SDK 310.9.16) loaded. Selecting this mode activates DLSS on an RTX GPU (NGX initialisation + feature creation run then); on hardware without an RTX GPU activation fails with a clear error and frame generation falls back to Off."
        }
        DlssStatus::UnsupportedPlatform => {
            "DLSS is not available on this platform (needs Windows or Linux x86_64). The mode stays selectable, but activation will fail with a clear error and frame generation falls back to Off."
        }
        DlssStatus::NoNvidiaGpu => {
            "DLSS needs an NVIDIA RTX GPU; this adapter is not NVIDIA. The mode stays selectable, but activation will fail with a clear error and frame generation falls back to Off."
        }
        DlssStatus::LibraryNotFound => {
            "DLSS runtime not found (no NGX DLSS-G library downloaded, vendored, or installed) — use the \"DLSS runtime\" row in the frame-generation settings to download it from NVIDIA's official DLSS release. The mode stays selectable, but activation will fail with a clear error and frame generation falls back to Off."
        }
        DlssStatus::LibraryLoadFailed => {
            "DLSS runtime found but could not be loaded, or an NGX entry point is missing. The mode stays selectable, but activation will fail with a clear error and frame generation falls back to Off."
        }
    };
    vec![
        FrameGenOption {
            mode: FrameGenMode::Off,
            label: "Off",
            supported: true,
            note: "Plain rendering, no frame generation.",
        },
        FrameGenOption {
            mode: FrameGenMode::Auto,
            label: "Auto",
            supported: true,
            note: "Resolves to DLSS when DLSS activation succeeds, else FSR if proven, else Off. The generic interpolation pass is separate, not a dropdown mode.",
        },
        FrameGenOption {
            mode: FrameGenMode::Fsr,
            label: if caps.fsr_supported {
                "AMD FSR Frame Gen"
            } else {
                "AMD FSR Frame Gen — unsupported"
            },
            supported: caps.fsr_supported,
            note: if caps.fsr_supported {
                "All 17 FSR 3 chain passes load on this adapter (construction-time probe: patched SPIR-V + Vulkan passthrough for the image-atomic passes). The FsrPipeline module that dispatches the chain and generates interpolated frames is not built yet, so selecting FSR resolves but generates no frames until it lands; presentation/pacing integration is still pending after that."
            } else {
                "Full FSR 3 frame generation cannot run on this adapter: the pipeline probe could not create every chain pass (needs Vulkan with SUBGROUP + PASSTHROUGH_SHADERS; see the probe reasons). The shaders are vendored and the renderer produces the motion-vector/depth/exposure/HUD-less inputs every render, but this mode can never activate here."
            },
        },
        FrameGenOption {
            mode: FrameGenMode::Dlss,
            label: "NVIDIA DLSS Frame Gen",
            supported: caps.dlss_supported,
            note: dlss_note,
        },
    ]
}

/// Real AMD FSR 3 shaders, vendored as compiled SPIR-V.
///
/// Source: FidelityFX SDK 2.4.0, commit
/// `7539ae8b6568ad29ed78a753404351daf3b5cca7` (MIT), fetched file by file
/// from `raw.githubusercontent.com` — no clone — into
/// `vendor/fidelityfx/` (see `vendor/fidelityfx/VENDORED.md` for the
/// licence proof, the full file list, and the exact DXC command that
/// produced these `.spv` files from the vendored `.hlsl`). All 37 HLSL
/// compute passes compiled with DXC 1.8.2505.1 and all 37 pass
/// `spirv-val`; only 18 of the 37 load as wgpu shader modules (naga 30
/// rejects the rest — see [`FSR3_WGPU_REJECTED_PASSES`]).
///
/// Binding layout: DXC was run with `-fvk-b-shift 0 0 -fvk-t-shift 100 0
/// -fvk-u-shift 200 0 -fvk-s-shift 300 0`, so constant buffers are at
/// binding 0+, sampled textures at 100+, storage images at 200+,
/// samplers at 300+ (without the shifts, HLSL `b0`/`t0`/`u0` all land
/// on Vulkan binding 0 and collide).
macro_rules! fsr3_spv {
    ($name:literal) => {
        include_bytes!(concat!("../../../vendor/fidelityfx/spv/", $name, ".spv"))
    };
}

/// Every vendored FSR 3 SPIR-V pass: `(pass name, SPIR-V bytes)`.
/// Pass names are the HLSL file stems (entry point is always `CS`).
pub const FSR3_PASSES: &[(&str, &[u8])] = &[
    // Frame interpolation (11) — FidelityFX SDK 2.4.0, MIT.
    ("ffx_frameinterpolation_setup_pass", fsr3_spv!("ffx_frameinterpolation_setup_pass")),
    ("ffx_frameinterpolation_reconstruct_previous_depth_pass", fsr3_spv!("ffx_frameinterpolation_reconstruct_previous_depth_pass")),
    ("ffx_frameinterpolation_reconstruct_and_dilate_pass", fsr3_spv!("ffx_frameinterpolation_reconstruct_and_dilate_pass")),
    ("ffx_frameinterpolation_game_motion_vector_field_pass", fsr3_spv!("ffx_frameinterpolation_game_motion_vector_field_pass")),
    ("ffx_frameinterpolation_optical_flow_vector_field_pass", fsr3_spv!("ffx_frameinterpolation_optical_flow_vector_field_pass")),
    ("ffx_frameinterpolation_compute_inpainting_pyramid_pass", fsr3_spv!("ffx_frameinterpolation_compute_inpainting_pyramid_pass")),
    ("ffx_frameinterpolation_compute_game_vector_field_inpainting_pyramid_pass", fsr3_spv!("ffx_frameinterpolation_compute_game_vector_field_inpainting_pyramid_pass")),
    ("ffx_frameinterpolation_disocclusion_mask_pass", fsr3_spv!("ffx_frameinterpolation_disocclusion_mask_pass")),
    ("ffx_frameinterpolation_inpainting_pass", fsr3_spv!("ffx_frameinterpolation_inpainting_pass")),
    ("ffx_frameinterpolation_pass", fsr3_spv!("ffx_frameinterpolation_pass")),
    ("ffx_frameinterpolation_debug_view_pass", fsr3_spv!("ffx_frameinterpolation_debug_view_pass")),
    // Optical flow (7).
    ("ffx_opticalflow_prepare_luma_pass", fsr3_spv!("ffx_opticalflow_prepare_luma_pass")),
    ("ffx_opticalflow_compute_luminance_pyramid_pass", fsr3_spv!("ffx_opticalflow_compute_luminance_pyramid_pass")),
    ("ffx_opticalflow_generate_scd_histogram_pass", fsr3_spv!("ffx_opticalflow_generate_scd_histogram_pass")),
    ("ffx_opticalflow_compute_scd_divergence_pass", fsr3_spv!("ffx_opticalflow_compute_scd_divergence_pass")),
    ("ffx_opticalflow_compute_optical_flow_advanced_pass_v5", fsr3_spv!("ffx_opticalflow_compute_optical_flow_advanced_pass_v5")),
    ("ffx_opticalflow_filter_optical_flow_pass_v5", fsr3_spv!("ffx_opticalflow_filter_optical_flow_pass_v5")),
    ("ffx_opticalflow_scale_optical_flow_advanced_pass_v5", fsr3_spv!("ffx_opticalflow_scale_optical_flow_advanced_pass_v5")),
    // FSR 2 upscaler (9) — shipped in the FSR 3 kit; FSR 3 upscaler
    // builds on it.
    ("ffx_fsr2_accumulate_pass", fsr3_spv!("ffx_fsr2_accumulate_pass")),
    ("ffx_fsr2_autogen_reactive_pass", fsr3_spv!("ffx_fsr2_autogen_reactive_pass")),
    ("ffx_fsr2_compute_luminance_pyramid_pass", fsr3_spv!("ffx_fsr2_compute_luminance_pyramid_pass")),
    ("ffx_fsr2_debug_blit", fsr3_spv!("ffx_fsr2_debug_blit")),
    ("ffx_fsr2_depth_clip_pass", fsr3_spv!("ffx_fsr2_depth_clip_pass")),
    ("ffx_fsr2_lock_pass", fsr3_spv!("ffx_fsr2_lock_pass")),
    ("ffx_fsr2_rcas_pass", fsr3_spv!("ffx_fsr2_rcas_pass")),
    ("ffx_fsr2_reconstruct_previous_depth_pass", fsr3_spv!("ffx_fsr2_reconstruct_previous_depth_pass")),
    ("ffx_fsr2_tcr_autogen_pass", fsr3_spv!("ffx_fsr2_tcr_autogen_pass")),
    // FSR 3 upscaler (10).
    ("ffx_fsr3upscaler_accumulate_pass", fsr3_spv!("ffx_fsr3upscaler_accumulate_pass")),
    ("ffx_fsr3upscaler_autogen_reactive_pass", fsr3_spv!("ffx_fsr3upscaler_autogen_reactive_pass")),
    ("ffx_fsr3upscaler_debug_view_pass", fsr3_spv!("ffx_fsr3upscaler_debug_view_pass")),
    ("ffx_fsr3upscaler_luma_instability_pass", fsr3_spv!("ffx_fsr3upscaler_luma_instability_pass")),
    ("ffx_fsr3upscaler_luma_pyramid_pass", fsr3_spv!("ffx_fsr3upscaler_luma_pyramid_pass")),
    ("ffx_fsr3upscaler_prepare_inputs_pass", fsr3_spv!("ffx_fsr3upscaler_prepare_inputs_pass")),
    ("ffx_fsr3upscaler_prepare_reactivity_pass", fsr3_spv!("ffx_fsr3upscaler_prepare_reactivity_pass")),
    ("ffx_fsr3upscaler_rcas_pass", fsr3_spv!("ffx_fsr3upscaler_rcas_pass")),
    ("ffx_fsr3upscaler_shading_change_pass", fsr3_spv!("ffx_fsr3upscaler_shading_change_pass")),
    ("ffx_fsr3upscaler_shading_change_pyramid_pass", fsr3_spv!("ffx_fsr3upscaler_shading_change_pyramid_pass")),
];

/// Which vendored FSR 3 passes wgpu 30 can actually load, measured
/// on this VM (lavapipe, `fsr3_all_vendored_shaders_load_as_wgpu_modules`)
/// on a device that requests the FSR features (`SUBGROUP`,
/// `MEMORY_DECORATION_COHERENT`, `PASSTHROUGH_SHADERS` — see
/// [`probe_fsr_support`]).
///
/// **19 of the 37** SPIR-V passes survive naga 30's SPIR-V frontend
/// on such a device. The other 18 are rejected — see
/// [`FSR3_WGPU_REJECTED_PASSES`] — for four naga gaps, none of which
/// a different DXC flag fixes (verified: `-O0` still emits the same
/// constructs): image atomics (`InterlockedMin/Max` on `RWTexture2D`
/// → `OpImageTexelPointer` → `UnsupportedStorageClass(11)`; WebGPU
/// has no image atomics), wave quad ops (`GroupNonUniformQuad`),
/// subgroup elect (`GroupNonUniformElect`), and storage-image writes
/// without a format (`StorageImageWriteWithoutFormat`). The
/// `globallycoherent` (`@coherent`) case is no longer a rejection
/// on a device that requests `MEMORY_DECORATION_COHERENT`: the
/// setup pass loads unpatched (it is still also in
/// [`FSR3_PATCHED_PASSES`], whose copy loads without the feature).
/// Of the 18 rejected, 7 load after the word-level patches in
/// [`FSR3_PATCHED_PASSES`] and 11 load via passthrough in
/// [`FSR3_PASSTHROUGH_PASSES`] — so with both routes every one of
/// the 37 passes is loadable on a feature-enabled Vulkan device.
/// The loadable set includes the optical-flow entry pass
/// (`ffx_opticalflow_prepare_luma_pass`, wired end to end in
/// [`Renderer::fsr_optical_flow_prepare_luma`](crate::Renderer::fsr_optical_flow_prepare_luma))
/// and most upscaler passes.
pub const FSR3_WGPU_LOADABLE_PASSES: &[&str] = &[
    "ffx_frameinterpolation_setup_pass",
    "ffx_frameinterpolation_disocclusion_mask_pass",
    "ffx_frameinterpolation_debug_view_pass",
    "ffx_opticalflow_prepare_luma_pass",
    "ffx_opticalflow_filter_optical_flow_pass_v5",
    "ffx_opticalflow_scale_optical_flow_advanced_pass_v5",
    "ffx_fsr2_accumulate_pass",
    "ffx_fsr2_autogen_reactive_pass",
    "ffx_fsr2_debug_blit",
    "ffx_fsr2_depth_clip_pass",
    "ffx_fsr2_lock_pass",
    "ffx_fsr2_rcas_pass",
    "ffx_fsr3upscaler_accumulate_pass",
    "ffx_fsr3upscaler_autogen_reactive_pass",
    "ffx_fsr3upscaler_debug_view_pass",
    "ffx_fsr3upscaler_luma_instability_pass",
    "ffx_fsr3upscaler_prepare_reactivity_pass",
    "ffx_fsr3upscaler_rcas_pass",
    "ffx_fsr3upscaler_shading_change_pass",
];

/// The 18 vendored FSR 3 passes naga 30 (wgpu 30's shader compiler)
/// rejects on a feature-enabled device, with the exact error each
/// one fails with. `(pass name, naga error)`. If a future naga/wgpu
/// version accepts one of these, the test
/// `fsr3_all_vendored_shaders_load_as_wgpu_modules` fails and this
/// list must be updated — the failure is the signal, not something
/// to silence. Every pass here is covered by exactly one of
/// [`FSR3_PATCHED_PASSES`] (7) or [`FSR3_PASSTHROUGH_PASSES`] (11);
/// the test `fsr3_rejected_passes_are_covered_by_patch_or_passthrough`
/// pins that partition.
pub const FSR3_WGPU_REJECTED_PASSES: &[(&str, &str)] = &[
    ("ffx_frameinterpolation_reconstruct_previous_depth_pass", "UnsupportedStorageClass(11): image atomics (InterlockedMin/Max on RWTexture2D)"),
    ("ffx_frameinterpolation_reconstruct_and_dilate_pass", "UnsupportedStorageClass(11): image atomics (InterlockedMin/Max on RWTexture2D)"),
    ("ffx_frameinterpolation_game_motion_vector_field_pass", "UnsupportedStorageClass(11): image atomics (InterlockedMax on RWTexture2D)"),
    ("ffx_frameinterpolation_optical_flow_vector_field_pass", "UnsupportedStorageClass(11): image atomics (InterlockedMax on RWTexture2D)"),
    ("ffx_frameinterpolation_compute_inpainting_pyramid_pass", "UnsupportedCapability(GroupNonUniformQuad): wave quad ops"),
    ("ffx_frameinterpolation_compute_game_vector_field_inpainting_pyramid_pass", "UnsupportedCapability(GroupNonUniformQuad): wave quad ops"),
    ("ffx_frameinterpolation_inpainting_pass", "UnsupportedCapability(StorageImageWriteWithoutFormat): storage-image write with Unknown format"),
    ("ffx_frameinterpolation_pass", "UnsupportedCapability(StorageImageWriteWithoutFormat): storage-image write with Unknown format"),
    ("ffx_opticalflow_compute_luminance_pyramid_pass", "UnsupportedCapability(GroupNonUniformQuad): wave quad ops"),
    ("ffx_opticalflow_generate_scd_histogram_pass", "UnsupportedStorageClass(11): image atomics (InterlockedAdd histogram)"),
    ("ffx_opticalflow_compute_scd_divergence_pass", "UnsupportedStorageClass(11): image atomics"),
    ("ffx_opticalflow_compute_optical_flow_advanced_pass_v5", "UnsupportedInstruction(Function, GroupNonUniformElect): WaveIsFirstLane / subgroup elect"),
    ("ffx_fsr2_compute_luminance_pyramid_pass", "UnsupportedCapability(GroupNonUniformQuad): wave quad ops"),
    ("ffx_fsr2_reconstruct_previous_depth_pass", "UnsupportedStorageClass(11): image atomics (InterlockedMin/Max on RWTexture2D)"),
    ("ffx_fsr2_tcr_autogen_pass", "UnsupportedCapability(StorageImageWriteWithoutFormat): storage-image write with Unknown format"),
    ("ffx_fsr3upscaler_luma_pyramid_pass", "UnsupportedCapability(GroupNonUniformQuad): wave quad ops"),
    ("ffx_fsr3upscaler_prepare_inputs_pass", "UnsupportedStorageClass(11): image atomics"),
    ("ffx_fsr3upscaler_shading_change_pyramid_pass", "UnsupportedCapability(GroupNonUniformQuad): wave quad ops"),
];

/// The 8 vendored FSR 3 passes that load through naga 30 only after
/// the word-level patches in `vendor/fidelityfx/spv-patched/`
/// (regenerated at build time by `vendor/fidelityfx/tools/patch_fsr3_spv.py`
/// — see `spv-patched/README.md` for exactly what each patch changes
/// and why). 7 of the 8 are in [`FSR3_WGPU_REJECTED_PASSES`]; the
/// 8th, the setup pass, also loads unpatched on a device that
/// requests `MEMORY_DECORATION_COHERENT`, and its patched copy is
/// what the pipeline uses so the chain does not depend on that
/// feature. Patched passes need the device feature `SUBGROUP` for
/// the quad/elect ones; the format-less ones load with empty
/// capabilities. The `-FLT_MAX` (inpainting) and Elect→lane-0
/// (optical flow) substitutions need numerical A/B validation
/// against the originals (via passthrough) before they count as
/// correct — the A/B tests belong to the not-yet-built
/// `FsrPipeline` module and have not run.
pub const FSR3_PATCHED_PASSES: &[&str] = &[
    "ffx_frameinterpolation_inpainting_pass",
    "ffx_frameinterpolation_pass",
    "ffx_fsr2_tcr_autogen_pass",
    "ffx_frameinterpolation_setup_pass",
    "ffx_frameinterpolation_compute_inpainting_pyramid_pass",
    "ffx_frameinterpolation_compute_game_vector_field_inpainting_pyramid_pass",
    "ffx_opticalflow_compute_luminance_pyramid_pass",
    "ffx_opticalflow_compute_optical_flow_advanced_pass_v5",
];

/// The 11 vendored FSR 3 passes naga 30 cannot accept at all
/// (image atomics — naga has no Image storage class) that load via
/// `Device::create_shader_module_passthrough` on Vulkan behind the
/// `PASSTHROUGH_SHADERS` device feature (see
/// [`fsr3_passthrough_shader_module`]). 3 of the 11 are dual-class
/// (quad + atomics): patching the quad capability alone does not
/// make them load. Non-Vulkan backends cannot run these passes at
/// all — FSR stays honestly unavailable there.
pub const FSR3_PASSTHROUGH_PASSES: &[&str] = &[
    "ffx_frameinterpolation_reconstruct_previous_depth_pass",
    "ffx_frameinterpolation_reconstruct_and_dilate_pass",
    "ffx_frameinterpolation_game_motion_vector_field_pass",
    "ffx_frameinterpolation_optical_flow_vector_field_pass",
    "ffx_opticalflow_generate_scd_histogram_pass",
    "ffx_opticalflow_compute_scd_divergence_pass",
    "ffx_fsr2_compute_luminance_pyramid_pass",
    "ffx_fsr2_reconstruct_previous_depth_pass",
    "ffx_fsr3upscaler_luma_pyramid_pass",
    "ffx_fsr3upscaler_prepare_inputs_pass",
    "ffx_fsr3upscaler_shading_change_pyramid_pass",
];

/// The 6 passthrough passes the frame-interpolation + optical-flow
/// chain needs (the other 5 passthrough passes belong to the FSR 2
/// / FSR 3 upscalers, which the chain does not run).
pub const FSR3_PIPELINE_PASSTHROUGH_PASSES: &[&str] = &[
    "ffx_frameinterpolation_reconstruct_previous_depth_pass",
    "ffx_frameinterpolation_reconstruct_and_dilate_pass",
    "ffx_frameinterpolation_game_motion_vector_field_pass",
    "ffx_frameinterpolation_optical_flow_vector_field_pass",
    "ffx_opticalflow_generate_scd_histogram_pass",
    "ffx_opticalflow_compute_scd_divergence_pass",
];
/// (e.g. `"ffx_opticalflow_prepare_luma_pass"`). `None` for an
/// unknown pass — never a panic, never a fallback to another shader.
pub fn fsr3_spirv(pass: &str) -> Option<&'static [u8]> {
    FSR3_PASSES
        .iter()
        .find(|(name, _)| *name == pass)
        .map(|(_, bytes)| *bytes)
}

/// Create a wgpu shader module from a vendored real FSR 3 SPIR-V
/// pass. Returns `None` for an unknown pass name. Module creation
/// runs the SPIR-V through naga's SPIR-V frontend (wgpu 30 `spirv`
/// feature); a module that naga rejects fails here, loudly, instead
/// of silently substituting the generic interpolation shader.
pub fn fsr3_shader_module(device: &wgpu::Device, pass: &str) -> Option<wgpu::ShaderModule> {
    let bytes = fsr3_spirv(pass)?;
    Some(
        device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(pass),
            source: wgpu::util::make_spirv(bytes),
        }),
    )
}

/// Patched SPIR-V for a pass in [`FSR3_PATCHED_PASSES`], as
/// regenerated by the build script from the vendored originals (see
/// `build.rs` + `vendor/fidelityfx/tools/patch_fsr3_spv.py`). The
/// bytes are embedded from `$OUT_DIR/fsr3-patched/`. `None` for a
/// pass that has no patched copy.
macro_rules! fsr3_patched_spv {
    ($name:literal) => {
        include_bytes!(concat!(env!("OUT_DIR"), "/fsr3-patched/", $name, ".spv"))
    };
}

/// Create a wgpu shader module from the patched SPIR-V of a pass in
/// [`FSR3_PATCHED_PASSES`]. Returns `None` for a pass that has no
/// patched copy. Like [`fsr3_shader_module`] this runs through
/// naga — the whole point of the patches is that these pass naga
/// on a feature-enabled device. The workgroup size for each patched
/// pass is the same as its original (the patcher never touches
/// entry points or execution modes).
pub fn fsr3_patched_shader_module(device: &wgpu::Device, pass: &str) -> Option<wgpu::ShaderModule> {
    let bytes: &[u8] = match pass {
        "ffx_frameinterpolation_inpainting_pass" => fsr3_patched_spv!("ffx_frameinterpolation_inpainting_pass"),
        "ffx_frameinterpolation_pass" => fsr3_patched_spv!("ffx_frameinterpolation_pass"),
        "ffx_fsr2_tcr_autogen_pass" => fsr3_patched_spv!("ffx_fsr2_tcr_autogen_pass"),
        "ffx_frameinterpolation_setup_pass" => fsr3_patched_spv!("ffx_frameinterpolation_setup_pass"),
        "ffx_frameinterpolation_compute_inpainting_pyramid_pass" => {
            fsr3_patched_spv!("ffx_frameinterpolation_compute_inpainting_pyramid_pass")
        }
        "ffx_frameinterpolation_compute_game_vector_field_inpainting_pyramid_pass" => {
            fsr3_patched_spv!("ffx_frameinterpolation_compute_game_vector_field_inpainting_pyramid_pass")
        }
        "ffx_opticalflow_compute_luminance_pyramid_pass" => {
            fsr3_patched_spv!("ffx_opticalflow_compute_luminance_pyramid_pass")
        }
        "ffx_opticalflow_compute_optical_flow_advanced_pass_v5" => {
            fsr3_patched_spv!("ffx_opticalflow_compute_optical_flow_advanced_pass_v5")
        }
        _ => return None,
    };
    Some(
        device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(pass),
            source: wgpu::util::make_spirv(bytes),
        }),
    )
}

/// The workgroup size of each passthrough pass (from the compiled
/// SPIR-V execution modes, same source as the DXC `[numthreads]`
/// in the vendored HLSL). Passthrough module creation needs the
/// entry-point workgroup sizes up front — there is no naga to
/// re-derive them.
pub fn fsr3_passthrough_workgroup_size(pass: &str) -> Option<(u32, u32, u32)> {
    Some(match pass {
        "ffx_frameinterpolation_reconstruct_previous_depth_pass" => (16, 16, 1),
        "ffx_frameinterpolation_reconstruct_and_dilate_pass" => (8, 8, 1),
        "ffx_frameinterpolation_game_motion_vector_field_pass" => (8, 8, 1),
        "ffx_frameinterpolation_optical_flow_vector_field_pass" => (8, 8, 1),
        "ffx_opticalflow_generate_scd_histogram_pass" => (32, 8, 1),
        "ffx_opticalflow_compute_scd_divergence_pass" => (256, 1, 1),
        "ffx_fsr2_compute_luminance_pyramid_pass" => (64, 1, 1),
        "ffx_fsr2_reconstruct_previous_depth_pass" => (16, 16, 1),
        "ffx_fsr3upscaler_luma_pyramid_pass" => (64, 1, 1),
        "ffx_fsr3upscaler_prepare_inputs_pass" => (8, 8, 1),
        "ffx_fsr3upscaler_shading_change_pyramid_pass" => (64, 1, 1),
        _ => return None,
    })
}

/// Create a wgpu shader module from a vendored FSR 3 SPIR-V pass in
/// [`FSR3_PASSTHROUGH_PASSES`] by sending the raw SPIR-V straight
/// to the driver (`vkCreateShaderModule`), bypassing naga entirely.
/// Vulkan-only, and only when the device was created with
/// `PASSTHROUGH_SHADERS`: returns `None` — never a panic — when
/// the feature is absent or the pass is not a passthrough pass.
/// `create_shader_module_passthrough` is `unsafe` because the SPIR-V
/// is not validated by naga; the bytes here are the vendored
/// FidelityFX SDK 2.4.0 outputs, all of which pass `spirv-val`.
/// `entry_points` carries the one `CS` entry point with its
/// workgroup size (from [`fsr3_passthrough_workgroup_size`]).
pub fn fsr3_passthrough_shader_module(
    device: &wgpu::Device,
    pass: &str,
) -> Option<wgpu::ShaderModule> {
    if !device
        .features()
        .contains(wgpu::Features::PASSTHROUGH_SHADERS)
    {
        return None;
    }
    let workgroup_size = fsr3_passthrough_workgroup_size(pass)?;
    let bytes = fsr3_spirv(pass)?;
    let words: Vec<u32> = bytes
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    // SAFETY: the SPIR-V is the vendored FidelityFX SDK output (all
    // 37 files pass spirv-val); the entry point name and workgroup
    // size come from the same compiled file's execution mode. The
    // device was created with PASSTHROUGH_SHADERS (checked above).
    Some(unsafe {
        device.create_shader_module_passthrough(wgpu::ShaderModuleDescriptorPassthrough {
            label: Some(pass),
            entry_points: std::borrow::Cow::Borrowed(&[wgpu::PassthroughShaderEntryPoint {
                name: std::borrow::Cow::Borrowed("CS"),
                workgroup_size,
            }]),
            spirv: Some(std::borrow::Cow::Borrowed(words.as_slice())),
            dxil: None,
            hlsl: None,
            metallib: None,
            msl: None,
            glsl: None,
            wgsl: None,
        })
    })
}

/// The one real FSR 3 pass wired end to end:
/// `ffx_opticalflow_prepare_luma_pass` — the entry point of FSR 3
/// optical flow. It reads the current colour frame and writes one
/// luma byte per pixel (`RWTexture2D<uint>`, full resolution).
/// Chosen because its ONLY input is the current colour frame, which
/// the renderer already has; every other FSR 3 pass needs inputs the
/// engine does not provide (see [`FSR3_MISSING_INPUTS`]).
pub const FSR3_PREPARE_LUMA_PASS: &str = "ffx_opticalflow_prepare_luma_pass";
/// Bindings of the prepare-luma pass (from the compiled SPIR-V:
/// `cbOF` = 0, `r_input_color` = 100, `rw_optical_flow_input` = 200).
pub const FSR3_PREPARE_LUMA_BIND_CB: u32 = 0;
pub const FSR3_PREPARE_LUMA_BIND_SRV_COLOR: u32 = 100;
pub const FSR3_PREPARE_LUMA_BIND_UAV_LUMA: u32 = 200;
/// Thread-group size of the pass (`[numthreads(16, 16, 1)]`); each
/// thread covers a 2x2 pixel block, so the dispatch is
/// `ceil(width / 32) x ceil(height / 32)`.
pub const FSR3_PREPARE_LUMA_THREAD_GROUP: u32 = 16;
pub const FSR3_PREPARE_LUMA_PIXELS_PER_THREAD: u32 = 2;
/// Size of the `cbOF` constant buffer (`FFX_OPTICALFLOW_CONSTANT_BUFFER_1_SIZE`
/// = 8 dwords = 32 bytes): `int2 iInputLumaResolution`, `uint
/// uOpticalFlowPyramidLevel`, `uint uOpticalFlowPyramidLevelCount`,
/// `uint iFrameIndex`, `uint backbufferTransferFunction`, `float2
/// minMaxLuminance`.
pub const FSR3_PREPARE_LUMA_CB_SIZE: usize = 32;

/// The `cbOF` constant buffer for the prepare-luma pass, as 32 bytes.
/// `transfer_function` 0 = linear LDR (the renderer's RGBA8 frames are
/// treated as linear); pyramid level/count are unused by this pass
/// (0 / 1); `min_max_luminance` is only read by the PQ/scRGB paths
/// (transfer 1/2), so (0, 1) is a safe placeholder here.
pub fn fsr3_prepare_luma_cb(width: u32, height: u32, frame_index: u32) -> [u8; FSR3_PREPARE_LUMA_CB_SIZE] {
    // Level-0 special case of fsr3_cb_of_full: level 0, count 1,
    // transfer 0 (linear LDR), min/max (0, 1). Delegating keeps
    // the two builders byte-identical by construction.
    fsr3_cb_of_full(width, height, 0, 1, frame_index, 0, (0.0, 1.0))
}

/// The general `cbOF` constant buffer (32 bytes), of which
/// [`fsr3_prepare_luma_cb`] is the level-0 special case. Layout
/// (`FFX_OPTICALFLOW_CONSTANT_BUFFER_1_SIZE` = 8 dwords):
/// `int2 iInputLumaResolution`, `uint uOpticalFlowPyramidLevel`,
/// `uint uOpticalFlowPyramidLevelCount`, `uint iFrameIndex`, `uint
/// backbufferTransferFunction`, `float2 minMaxLuminance`. The
/// optical-flow chain uses this for every level: level L reads the
/// luma pyramid at level L (the prepare-luma pass itself is level
/// 0 of 7 — `level_count` 7 when the pyramid is built).
pub fn fsr3_cb_of_full(
    width: u32,
    height: u32,
    pyramid_level: u32,
    pyramid_level_count: u32,
    frame_index: u32,
    transfer_function: u32,
    min_max_luminance: (f32, f32),
) -> [u8; FSR3_PREPARE_LUMA_CB_SIZE] {
    let words: [u32; 8] = [
        width,
        height,
        pyramid_level,
        pyramid_level_count,
        frame_index,
        transfer_function,
        min_max_luminance.0.to_bits(),
        min_max_luminance.1.to_bits(),
    ];
    let mut out = [0u8; FSR3_PREPARE_LUMA_CB_SIZE];
    for (i, w) in words.iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&w.to_le_bytes());
    }
    out
}

/// Size of the `cbFI` constant buffer (48 dwords = 192 bytes),
/// `FFX_FRAMEINTERPOLATION_CONSTANT_BUFFER_1_SIZE`.
pub const FSR3_CB_FI_SIZE: usize = 192;

/// Size of the `cbInpaintingPyramid` constant buffer (4 dwords =
/// 16 bytes): `mips`, `numWorkGroups`, `workGroupOffset` (uint2).
pub const FSR3_CB_INPAINTING_PYRAMID_SIZE: usize = 16;

/// Result of [`spd_setup`]: the SPD (single-pass downsampler)
/// dispatch parameters shared by the optical-flow luminance
/// pyramid and the two inpainting pyramids (from the vendored
/// `ffx_spd.h` `ffxSpdSetup`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpdSetup {
    /// `min(floor(log2(max(width, height))), 12)`.
    pub mips: u32,
    /// `ceil(width / 64) * ceil(height / 64)`.
    pub num_work_groups: u32,
    /// Always `(0, 0)` for a full-frame pyramid.
    pub work_group_offset: (u32, u32),
    /// Dispatch: `(ceil(width / 64), ceil(height / 64))`.
    pub dispatch: (u32, u32),
}

/// `ffxSpdSetup` from the vendored `ffx_spd.h`: the pyramid for a
/// `width x height` image has `mips` levels and is dispatched over
/// `ceil(width / 64) x ceil(height / 64)` workgroups of 64 threads.
pub fn spd_setup(width: u32, height: u32) -> SpdSetup {
    let max_dim = width.max(height).max(1);
    let mips = (31 - max_dim.leading_zeros()).min(12);
    let dx = width.div_ceil(64);
    let dy = height.div_ceil(64);
    SpdSetup {
        mips,
        num_work_groups: dx * dy,
        work_group_offset: (0, 0),
        dispatch: (dx, dy),
    }
}

/// The `cbInpaintingPyramid` constant buffer (16 bytes) for an SPD
/// pyramid pass: `mips`, `numWorkGroups`, `workGroupOffset`
/// (uint2), from [`spd_setup`] (the optical-flow luminance
/// pyramid uses `mips = 6` instead of the `spd_setup` value).
pub fn fsr3_cb_inpainting_pyramid(setup: SpdSetup) -> [u8; FSR3_CB_INPAINTING_PYRAMID_SIZE] {
    let words: [u32; 4] = [
        setup.mips,
        setup.num_work_groups,
        setup.work_group_offset.0,
        setup.work_group_offset.1,
    ];
    let mut out = [0u8; FSR3_CB_INPAINTING_PYRAMID_SIZE];
    for (i, w) in words.iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&w.to_le_bytes());
    }
    out
}

/// Inputs the FULL FSR 3 frame-generation pipeline still needs
/// that the engine does not provide. The per-frame inputs that
/// used to head this list — game motion vectors, current +
/// previous depth, exposure, HUD-less colour, and camera jitter —
/// are now produced by every render; see [`FrameGenInputs`]
/// (motion vectors, depth, HUD-less colour, exposure, jitter) and
/// [`Renderer::frame_gen_inputs`](crate::Renderer::frame_gen_inputs).
/// The frame-interpolation + optical-flow passes themselves
/// all load on a feature-enabled Vulkan device (see
/// [`FSR3_PATCHED_PASSES`] / [`FSR3_PASSTHROUGH_PASSES`]), and
/// the consumption interface is defined ([`FsrFrameInputs`]).
/// What remains is the pipeline module that dispatches the
/// chain, and then presentation.
pub const FSR3_MISSING_INPUTS: &[&str] = &[
    "FsrPipeline module (crates/renderer/src/fsr_pipeline.rs) — the dispatch chain, resource allocation, frame history, and pacing that turn the 17 loadable passes into interpolated frames; not yet built",
    "swapchain pacing / frame-pacing + UI composition — the FSR 3 swapchain layer is DX12/Vulkan-C++ only and was not vendored; once the pipeline produces interpolated frames, nothing presents them yet",
];

/// The consumption interface for the full FSR 3
/// frame-interpolation pipeline: one frame's worth of renderer
/// inputs, adapted from [`FrameGenInputs`] plus the one texture
/// the renderer does not keep — the previous frame's HUD-less
/// colour. The (not yet built) `FsrPipeline` will keep that
/// texture itself as frame history:
/// [`from_frame_gen_inputs`](FsrFrameInputs::from_frame_gen_inputs)
/// takes it as a parameter so the seam is explicit and the
/// pipeline — not the renderer — will own the history.
///
/// Conventions (from [`FrameGenInputs`], unchanged): motion
/// vectors in pixels (current + MV = previous-frame position),
/// depth raw device depth (`0` = near, `1` = far), colour
/// HUD-less, jitter in pixels, frame time in seconds. `exposure`
/// is kept for interface completeness — the FSR 3 interpolation
/// shaders have no exposure slot (exposure is an upscaler input),
/// so the pipeline ignores it. `reset` is `true` on the first
/// frame (or after a resize / pipeline rebuild): it drives `cbFI`
/// `reset` and the SCD history reset.
#[derive(Debug, Clone)]
pub struct FsrFrameInputs {
    pub width: u32,
    pub height: u32,
    pub frame_index: u64,
    /// Current-frame HUD-less colour.
    pub colour_current: wgpu::Texture,
    /// Previous-frame HUD-less colour; `None` on the first frame
    /// (the pipeline substitutes the current frame).
    pub colour_previous: Option<wgpu::Texture>,
    /// Current-frame raw depth ([`DEPTH_FORMAT`]).
    pub depth_current: wgpu::Texture,
    /// Previous-frame raw depth; the current depth texture on the
    /// first frame.
    pub depth_previous: wgpu::Texture,
    /// Per-pixel motion vectors, in pixels ([`VELOCITY_FORMAT`]).
    pub motion_vectors: wgpu::Texture,
    /// Exposure / pre-exposure (kept for interface completeness;
    /// the interpolation shaders have no exposure slot).
    pub exposure: f32,
    /// Camera jitter applied to this frame, in pixels.
    pub jitter: [f32; 2],
    /// Seconds between this render and the previous one.
    pub frame_time_seconds: f32,
    /// Camera near plane (world units), for `cbFI` `cameraNear`.
    pub camera_near: f32,
    /// Camera far plane (world units), for `cbFI` `cameraFar`.
    pub camera_far: f32,
    /// Vertical field of view in degrees for a perspective camera;
    /// `None` for an orthographic camera (no exact `cbFI`
    /// `fDeviceToViewDepth` form — the pipeline approximates it
    /// and documents the approximation).
    pub vertical_fov_degrees: Option<f32>,
    /// `true` on the first frame / after a resize / after a
    /// pipeline rebuild (drives `cbFI` `reset`).
    pub reset: bool,
}

impl FsrFrameInputs {
    /// Adapt a [`FrameGenInputs`] snapshot to the FSR pipeline
    /// seam. `colour_previous` is the previous frame's HUD-less
    /// colour texture (owned by the pipeline's frame history);
    /// pass `None` on the first frame. `reset` is `true` on the
    /// first frame or after a resize.
    pub fn from_frame_gen_inputs(
        inputs: &FrameGenInputs,
        colour_previous: Option<wgpu::Texture>,
        reset: bool,
    ) -> Self {
        Self {
            width: inputs.width,
            height: inputs.height,
            frame_index: inputs.frame_index,
            colour_current: inputs.hudless_colour.clone(),
            colour_previous,
            depth_current: inputs.depth_current.clone(),
            depth_previous: inputs.depth_previous.clone(),
            motion_vectors: inputs.velocity.clone(),
            exposure: inputs.exposure,
            jitter: inputs.jitter,
            frame_time_seconds: inputs.frame_time_seconds,
            camera_near: inputs.camera_near,
            camera_far: inputs.camera_far,
            vertical_fov_degrees: inputs.vertical_fov_degrees,
            reset,
        }
    }

    /// FSR 3's `motionVectorScale`: `1 / renderSize`.
    pub fn motion_vector_scale(&self) -> [f32; 2] {
        [
            1.0 / self.width as f32,
            1.0 / self.height as f32,
        ]
    }
}

/// The `cbFI` constant buffer (192 bytes, 48 dwords) for the
/// frame-interpolation passes, in HLSL cbuffer order (from the
/// vendored `ffx_frameinterpolation_callbacks_hlsl.h`):
/// `renderSize` int2, `displaySize` int2, `displaySizeRcp`
/// float2, `cameraNear`, `cameraFar`, `colorRectSize` int2,
/// `Mode` i32, `reset` i32, `fDeviceToViewDepth` float4,
/// `deltaTime` f32, `HUDLessAttachedFactor` i32,
/// `distortionFieldSize` int2, `opticalFlowScale` float2,
/// `opticalFlowBlockSize` i32, `dispatchFlags` u32,
/// `maxRenderSize` int2, `opticalFlowHalfResMode` i32,
/// `NumInstances` i32, `interpolationRectBase` int2,
/// `interpolationRectSize` int2, `debugBarColor` float3,
/// `backBufferTransferFunction` u32, `minMaxLuminance` float2,
/// `fTanHalfFOV` f32, `_pad1` i32, `fJitter` float2,
/// `fMotionVectorScale` float2, `colorRectBase` int2, `_pad2` int2.
///
/// Values for this renderer (no upscaling — render == display):
/// sizes are all `(width, height)`, bases `(0, 0)`; `Mode` 0
/// (frame interpolation only); `deltaTime` is in **milliseconds**
/// (the API doc: `deltaTime` in ms); `HUDLessAttachedFactor` 1;
/// `opticalFlowScale` and `fMotionVectorScale` are `1 / renderSize`;
/// `opticalFlowBlockSize` 8; `dispatchFlags` 0; `opticalFlowHalfResMode`
/// 0; `NumInstances` 1; `debugBarColor` black. `transfer_function`
/// 0 = linear LDR for `Rgba8Unorm` uploads, 2 = sRGB (identity,
/// already linear) for the renderer's `Rgba8UnormSrgb` HUD-less
/// textures — pass `(0.0, 80.0)` as `min_max_luminance` with
/// transfer 2. `fDeviceToViewDepth` is derived from the
/// perspective projection: `[far / (far − near), far·near /
/// (far − near), tan(fovX / 2), tan(fovY / 2)]`; for an
/// orthographic camera there is no exact form, so the pipeline
/// uses `[1.0, 0.0, 1.0, 1.0]` (documented approximation).
pub fn fsr3_cb_fi(
    inputs: &FsrFrameInputs,
    transfer_function: u32,
    min_max_luminance: (f32, f32),
) -> [u8; FSR3_CB_FI_SIZE] {
    let w = inputs.width;
    let h = inputs.height;
    let (tan_half_fov_y, tan_half_fov_x) = match inputs.vertical_fov_degrees {
        Some(fov_deg) => {
            let tan_y = (fov_deg.to_radians() / 2.0).tan();
            let tan_x = tan_y * w as f32 / h as f32;
            (tan_y, tan_x)
        }
        None => (1.0, 1.0),
    };
    let (device_to_view_x, device_to_view_y) = match inputs.vertical_fov_degrees {
        Some(_) => {
            let near = inputs.camera_near;
            let far = inputs.camera_far;
            (far / (far - near), far * near / (far - near))
        }
        None => (1.0, 0.0),
    };
    // 48 dwords in cbuffer order. int2/i32 fields are stored as
    // their bit patterns; f32 fields via to_bits.
    let i = |v: i32| v as u32;
    let f = |v: f32| v.to_bits();
    let words: [u32; 48] = [
        w, h, // renderSize
        w, h, // displaySize
        f(1.0 / w as f32), f(1.0 / h as f32), // displaySizeRcp
        f(inputs.camera_near),
        f(inputs.camera_far),
        w, h, // colorRectSize
        i(0), // Mode: frame interpolation only
        i(inputs.reset as i32),
        f(device_to_view_x),
        f(device_to_view_y),
        f(tan_half_fov_x),
        f(tan_half_fov_y),
        f(inputs.frame_time_seconds * 1000.0), // deltaTime, ms
        i(1), // HUDLessAttachedFactor
        i(1), i(1), // distortionFieldSize (1x1 dummy field)
        f(1.0 / w as f32), f(1.0 / h as f32), // opticalFlowScale
        i(8), // opticalFlowBlockSize
        0,    // dispatchFlags
        w, h, // maxRenderSize
        i(0), // opticalFlowHalfResMode
        i(1), // NumInstances
        i(0), i(0), // interpolationRectBase
        w, h, // interpolationRectSize
        f(0.0), f(0.0), f(0.0), // debugBarColor
        transfer_function,
        f(min_max_luminance.0),
        f(min_max_luminance.1),
        f(tan_half_fov_y), // fTanHalfFOV
        i(0), // _pad1
        f(inputs.jitter[0]),
        f(inputs.jitter[1]),
        f(1.0 / w as f32), f(1.0 / h as f32), // fMotionVectorScale
        i(0), i(0), // colorRectBase
        i(0), i(0), // _pad2
    ];
    let mut out = [0u8; FSR3_CB_FI_SIZE];
    for (idx, word) in words.iter().enumerate() {
        out[idx * 4..(idx + 1) * 4].copy_from_slice(&word.to_le_bytes());
    }
    out
}

/// Frame-generation inputs, produced from real scene/render state
/// on every render — the consumer contract for the FSR 3
/// frame-interpolation pipeline and the DLSS-G evaluate call.
///
/// ## What each input is, and its convention
///
/// * **Motion vectors** ([`VELOCITY_FORMAT`], `Rg16Float`,
///   full resolution): per-pixel, in **pixels**, with the
///   convention both SDKs use — **current pixel position + motion
///   vector = that surface point's position in the previous
///   frame** (i.e. the vector is `previous − current`). Verified
///   against the vendored FSR 3 sources, not from memory:
///   `ffx_frameinterpolation_game_motion_vector_field.h` says
///   "pixel position in current frame + Game Motion Vector ->
///   pixel position in previous frame" and samples the previous
///   backbuffer at `uv + motionVector`; `LoadInputMotionVector`
///   (in `ffx_frameinterpolation_callbacks_hlsl.h`) multiplies the
///   raw input by `motionVectorScale`, which the samples set to
///   `1 / renderSize` — so the raw input is in pixels. DLSS uses
///   the same convention (its motion vectors point from the current
///   pixel to the corresponding previous-frame pixel) and the same
///   `R16G16_FLOAT` format. The vectors **include** camera jitter
///   (both clip positions are computed from the jittered
///   projections); FSR's `FFX_FRAMEINTERPOLATION_ENABLE_JITTER_MOTION_VECTORS`
///   flag / jitter-cancellation term and DLSS's jitter-offset
///   parameter exist precisely for that — pass [`FrameGenInputs::jitter`]
///   alongside. Pixels with no geometry read `(0, 0)` (the
///   velocity target is cleared to zero); fragments whose surface
///   point was behind the previous camera read `(0, 0)`; values
///   are clamped to ±4096 px so a degenerate reprojection can never
///   emit `inf`/`NaN` into the pipeline.
/// * **Depth** ([`DEPTH_FORMAT`], `R32Float`, full resolution):
///   the raw device depth from the main depth attachment
///   (`Depth24Plus`, non-inverted, `0` = near plane, `1` = far
///   plane / clear), copied out by a compute pass — never
///   linearised, never faked. This matches the FSR 3 input depth
///   (`Texture2D<float>` in the vendored callbacks; the
///   `FFX_FRAMEINTERPOLATION_ENABLE_DEPTH_INVERTED` flag exists for
///   inverted depth, and this renderer does not invert) and what
///   DLSS expects for its depth input. `depth_previous` is the
///   previous frame's depth texture; on the very first frame (or
///   after a resize) there is no previous frame, so it is the
///   current depth texture — the same "no previous frame means no
///   motion" convention the velocity buffer uses.
/// * **HUD-less colour**: the scene rendered into its own texture
///   before any UI overlay, vector path, or video frame is
///   composited — this is `currentBackBuffer_HUDLess` for FSR 3
///   and `DLSSG.HUDLess` for DLSS-G. Same format as the colour
///   target (`Rgba8UnormSrgb` headless, the surface format when
///   presented).
/// * **Exposure**: the engine has **no** exposure concept anywhere
///   (no tone mapping, no auto-exposure in the scene data), so this
///   is an explicit renderer uniform, default `1.0`, settable with
///   [`Renderer::set_exposure`](crate::Renderer::set_exposure) —
///   a chosen value, never a fake measured one. It is FSR 3's
///   `preExposure` / DLSS's pre-exposure input.
/// * **Jitter**: sub-pixel camera jitter in **pixels** (`+x` right,
///   `+y` down — the shift applied to the rendered image), from a
///   deterministic Halton(2, 3) sequence ([`halton_jitter`]).
///   Jitter is **off by default** (it would shift every rendered
///   pixel by a sub-pixel amount); enable it with
///   [`Renderer::set_jitter_enabled`](crate::Renderer::set_jitter_enabled)
///   when a DLSS/FSR consumer needs it.
/// * **Frame time**: seconds between this render and the previous
///   one, measured with a monotonic clock by the renderer — or the
///   game loop's own delta, via
///   [`Renderer::set_frame_time_seconds`](crate::Renderer::set_frame_time_seconds).
///   First frame: `1/60` s, documented as the conventional
///   fallback, not a measurement.
///
/// ## How it is produced
///
/// The velocity pass replays the scene geometry after the colour
/// pass (the vertex shader reprojects each vertex with the
/// previous frame's view-projection and model matrix;
/// see `shader.wgsl`), the scene is rendered into the HUD-less
/// texture and blitted to the presented target before the UI
/// overlay pass, and a compute pass extracts raw depth into
/// `R32Float`. The renderer keeps the previous frame's
/// view-projection, per-object model matrices (keyed by object
/// id), and depth texture as history; a new object, or the first
/// frame, uses its current transform as its previous one, so its
/// velocity is exactly zero. [`Renderer::frame_gen_inputs`](crate::Renderer::frame_gen_inputs)
/// returns the latest snapshot; it is `None` until the first
/// render completes.
#[derive(Debug, Clone)]
pub struct FrameGenInputs {
    /// Render width in pixels.
    pub width: u32,
    /// Render height in pixels.
    pub height: u32,
    /// Index of the frame these inputs belong to (0-based;
    /// increments once per render).
    pub frame_index: u64,
    /// Per-pixel motion vectors ([`VELOCITY_FORMAT`]).
    pub velocity: wgpu::Texture,
    /// Current-frame raw depth ([`DEPTH_FORMAT`]).
    pub depth_current: wgpu::Texture,
    /// Previous-frame raw depth ([`DEPTH_FORMAT`]); the current
    /// depth texture on the first frame / after a resize.
    pub depth_previous: wgpu::Texture,
    /// Scene colour without UI/HUD/video composited, in
    /// [`Self::colour_format`].
    pub hudless_colour: wgpu::Texture,
    /// Format of [`Self::hudless_colour`] (the colour-target
    /// format of the render: `Rgba8UnormSrgb` headless, the
    /// surface format when presented).
    pub colour_format: wgpu::TextureFormat,
    /// Exposure / pre-exposure value (explicit uniform, default 1.0).
    pub exposure: f32,
    /// Camera jitter applied to this frame, in pixels
    /// (`+x` right, `+y` down). `[0, 0]` when jitter is off.
    pub jitter: [f32; 2],
    /// Seconds between this render and the previous one.
    pub frame_time_seconds: f32,
    /// Camera near plane (world units), for FSR 3's `cameraNear`.
    pub camera_near: f32,
    /// Camera far plane (world units), for FSR 3's `cameraFar`.
    pub camera_far: f32,
    /// Vertical field of view in degrees for a perspective camera;
    /// `None` for an orthographic camera (FSR 3's
    /// `cameraFovAngleVertical` has no ortho meaning).
    pub vertical_fov_degrees: Option<f32>,
    /// This frame's view-projection matrix WITHOUT jitter
    /// (column-major, as stored by the renderer's `Mat4`) — the
    /// matrix DLSS-G wants as `camera_view_to_clip` (transposed
    /// to row-major by [`FrameGenInputs::to_dlss_inputs`]).
    /// NGX explicitly wants the unjittered matrix; the jitter
    /// goes separately in [`Self::jitter`].
    pub view_proj: [f32; 16],
    /// Previous frame's view-projection matrix WITH that frame's
    /// jitter (column-major). Same convention as the velocity
    /// computation's `prev_view_proj`.
    pub prev_view_proj: [f32; 16],
}

impl FrameGenInputs {
    /// Default view of the velocity texture (whole texture, mip 0).
    pub fn velocity_view(&self) -> wgpu::TextureView {
        self.velocity
            .create_view(&wgpu::TextureViewDescriptor::default())
    }

    /// Default view of the current-frame depth texture.
    pub fn depth_current_view(&self) -> wgpu::TextureView {
        self.depth_current
            .create_view(&wgpu::TextureViewDescriptor::default())
    }

    /// Default view of the previous-frame depth texture.
    pub fn depth_previous_view(&self) -> wgpu::TextureView {
        self.depth_previous
            .create_view(&wgpu::TextureViewDescriptor::default())
    }

    /// Default view of the HUD-less colour texture.
    pub fn hudless_colour_view(&self) -> wgpu::TextureView {
        self.hudless_colour
            .create_view(&wgpu::TextureViewDescriptor::default())
    }

    /// FSR 3's `motionVectorScale`: the factor that converts the
    /// pixel-unit motion vectors in [`Self::velocity`] to UV units
    /// (`1 / renderSize` — see `LoadInputMotionVector`).
    pub fn motion_vector_scale(&self) -> [f32; 2] {
        [
            1.0 / self.width as f32,
            1.0 / self.height as f32,
        ]
    }

    /// Build the DLSS-G per-frame inputs ([`crate::dlss::DlssFrameInputs`])
    /// from these frame-gen inputs, plus the two textures the
    /// snapshot does not own: the presented backbuffer colour
    /// **with** HUD (`colour`) and the texture NGX writes the
    /// interpolated frame into (`output_interpolated`, same
    /// format and size as `colour`). The caller owns both and
    /// must keep them alive for the evaluate call, like the
    /// returned bundle's views.
    ///
    /// Returns `None` when the renderer is not on Vulkan (NGX
    /// is Vulkan-only here — `as_hal::<Vulkan>()` returns
    /// `None` elsewhere), when a texture has no `VkFormat`
    /// mapping, or when `colour` / `output_interpolated` do not
    /// match the frame dimensions. The conversion is mechanical:
    /// motion vectors are already in pixels (the range NGX
    /// expects), so `mvec_scale` is `1.0`; the pixel jitter in
    /// [`Self::jitter`] becomes the clip-space jitter NGX wants
    /// (`2*px/width`, `-2*px/height`); `camera_view_to_clip` is
    /// the **unjittered** view-projection ([`Self::view_proj`]),
    /// transposed to row-major; `reset` is true on the first
    /// frame (no history to connect to) — scene-cut detection is
    /// the caller's job, it can flip the flag before evaluating.
    ///
    /// Depth note: [`Self::depth_current`] is the `R32Float`
    /// copy (a colour-format image). `DlssSession::evaluate`
    /// marks the depth resource with a depth aspect
    /// (`to_ngx_resource_depth`); if NGX rejects a colour-format
    /// depth image with a depth-aspect range, the session needs
    /// the raw `Depth24Plus` attachment instead — it is not
    /// retained in this snapshot, say the word and it will be.
    pub fn to_dlss_inputs(
        &self,
        colour: &wgpu::Texture,
        output_interpolated: &wgpu::Texture,
    ) -> Option<DlssInputsBundle> {
        use crate::dlss::DlssFrameInputs;
        if colour.size().width != self.width
            || colour.size().height != self.height
            || output_interpolated.size().width != self.width
            || output_interpolated.size().height != self.height
        {
            return None;
        }
        let colour_view = colour.create_view(&wgpu::TextureViewDescriptor::default());
        let motion_view = self
            .velocity
            .create_view(&wgpu::TextureViewDescriptor::default());
        let depth_view = self
            .depth_current
            .create_view(&wgpu::TextureViewDescriptor::default());
        let hudless_view = self
            .hudless_colour
            .create_view(&wgpu::TextureViewDescriptor::default());
        let output_view =
            output_interpolated.create_view(&wgpu::TextureViewDescriptor::default());
        let colour_res = ngx_image_resource(colour, &colour_view, false)?;
        let motion_res = ngx_image_resource(&self.velocity, &motion_view, false)?;
        let depth_res = ngx_image_resource(&self.depth_current, &depth_view, false)?;
        let hudless_res = ngx_image_resource(&self.hudless_colour, &hudless_view, false)?;
        let output_res = ngx_image_resource(output_interpolated, &output_view, true)?;
        let inputs = DlssFrameInputs {
            width: self.width,
            height: self.height,
            colour: colour_res,
            motion_vectors: motion_res,
            depth: depth_res,
            hud_less: Some(hudless_res),
            output_interpolated: output_res,
            output_real: None,
            jitter_x: 2.0 * self.jitter[0] / self.width as f32,
            jitter_y: -2.0 * self.jitter[1] / self.height as f32,
            frame_time_seconds: self.frame_time_seconds,
            mvec_scale_x: 1.0,
            mvec_scale_y: 1.0,
            backbuffer_frame_id: self.frame_index,
            reset: self.frame_index == 0,
            camera_view_to_clip: Some(transpose_4x4(self.view_proj)),
            clip_to_camera_view: None,
            clip_to_prev_clip: None,
            prev_clip_to_clip: None,
            camera_near: Some(self.camera_near),
            camera_far: Some(self.camera_far),
            camera_fov: self
                .vertical_fov_degrees
                .map(|degrees| degrees.to_radians()),
            camera_aspect_ratio: Some(self.width as f32 / self.height as f32),
            color_buffers_hdr: false,
            depth_inverted: false,
            camera_motion_included: true,
            ortho_projection: self.vertical_fov_degrees.is_none(),
        };
        Some(DlssInputsBundle {
            inputs,
            views: vec![
                colour_view,
                motion_view,
                depth_view,
                hudless_view,
                output_view,
            ],
        })
    }
}

/// The DLSS-G inputs built by [`FrameGenInputs::to_dlss_inputs`],
/// plus the wgpu views that back the raw NGX handles in
/// [`DlssFrameInputs`]. The views MUST be kept alive until after
/// the NGX evaluate call returns — dropping a view destroys the
/// `VkImageView` its raw pointer names. Keep the whole bundle
/// alive for the evaluate call; the `DlssFrameInputs` inside it
/// must never outlive `views`.
pub struct DlssInputsBundle {
    pub inputs: crate::dlss::DlssFrameInputs,
    pub views: Vec<wgpu::TextureView>,
}

/// Transpose a 4x4 column-major matrix to row-major (and vice
/// versa — transposition is its own inverse). Used for
/// `camera_view_to_clip`, which NGX wants row-major while the
/// renderer stores matrices column-major.
pub fn transpose_4x4(m: [f32; 16]) -> [f32; 16] {
    let mut out = [0.0; 16];
    for col in 0..4 {
        for row in 0..4 {
            out[row * 4 + col] = m[col * 4 + row];
        }
    }
    out
}

/// The `VkFormat` value for a wgpu texture format the DLSS bridge
/// can hand to NGX, as a raw `u32` (via `ash`, not magic numbers
/// — `R8G8B8A8_SRGB` is 43, `B8G8R8A8_SRGB` 50,
/// `R16G16_SFLOAT` 83, `R32_SFLOAT` 100, `R8G8B8A8_UNORM` 37).
/// `None` for formats with no NGX meaning (depth-stencil
/// formats, compressed formats, …).
fn vk_format_for(format: wgpu::TextureFormat) -> Option<u32> {
    use ash::vk::Format as F;
    let format = match format {
        wgpu::TextureFormat::Rgba8UnormSrgb => F::R8G8B8A8_SRGB,
        wgpu::TextureFormat::Bgra8UnormSrgb => F::B8G8R8A8_SRGB,
        wgpu::TextureFormat::Rgba8Unorm => F::R8G8B8A8_UNORM,
        wgpu::TextureFormat::Rg16Float => F::R16G16_SFLOAT,
        wgpu::TextureFormat::R32Float => F::R32_SFLOAT,
        _ => return None,
    };
    Some(format.as_raw() as u32)
}

/// One wgpu texture as an NGX image resource: raw `VkImage` +
/// `VkImageView` handles out of the wgpu HAL, the `VkFormat`
/// value, and the texture's dimensions. `None` when the renderer
/// is not on Vulkan or the format has no `VkFormat` mapping.
/// The `view` must be a view of `texture` and must stay alive
/// while the returned resource is used (see [`DlssInputsBundle`]).
fn ngx_image_resource(
    texture: &wgpu::Texture,
    view: &wgpu::TextureView,
    read_write: bool,
) -> Option<crate::dlss::NgxImageResource> {
    use ash::vk::Handle;
    let format = vk_format_for(texture.format())?;
    // SAFETY: `as_hal` only hands out references to HAL objects
    // this texture/view owns, and `raw_handle` copies the handle
    // value out — nothing is moved, freed, or aliased mutably.
    // Each guard is dropped before the next `as_hal` call: the
    // guards share one snatch lock per device, and holding the
    // texture guard while acquiring the view guard panics on
    // recursive acquisition.
    let image = {
        let hal_texture = unsafe { texture.as_hal::<wgpu::hal::api::Vulkan>() }?;
        unsafe { hal_texture.raw_handle() }.as_raw() as usize as *mut core::ffi::c_void
    };
    let image_view = {
        let hal_view = unsafe { view.as_hal::<wgpu::hal::api::Vulkan>() }?;
        unsafe { hal_view.raw_handle() }.as_raw() as usize as *mut core::ffi::c_void
    };
    Some(crate::dlss::NgxImageResource {
        image,
        image_view,
        format,
        width: texture.size().width,
        height: texture.size().height,
        read_write,
    })
}

/// Format of the motion-vector texture: `R16G16_FLOAT`, the format
/// both FSR 3 (`r_input_motion_vectors`, loaded as `float4`, `.xy`
/// used) and DLSS-G expect for game motion vectors.
pub const VELOCITY_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rg16Float;

/// Format of the depth textures: `R32_FLOAT`, the format FSR 3's
/// input depth (`Texture2D<float>`) and DLSS-G's depth input use.
/// Values are raw device depth, `0` = near, `1` = far.
pub const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;

/// Largest motion-vector magnitude the velocity shader emits, in
/// pixels. A degenerate reprojection (surface point behind the
/// previous camera, or at the camera plane) is clamped to this
/// instead of emitting `inf`/`NaN` into the pipeline.
pub const VELOCITY_CLAMP_PIXELS: f32 = 4096.0;

/// Deterministic sub-pixel camera jitter for `frame_index`, in
/// pixels, from the Halton(2, 3) sequence — the same sequence
/// DLSS/FSR samples use. Each component is in `[-0.5, 0.5)`;
/// frame 0 is `(0, -1/6)`, frame 1 `(-0.25, 1/6)`. The values are
/// the shift applied to the rendered image (`+x` right, `+y`
/// down); [`apply_jitter_to_view_proj`] turns them into the
/// projection offset.
pub fn halton_jitter(frame_index: u64) -> [f32; 2] {
    fn halton(index: u64, base: u64) -> f32 {
        let mut result = 0.0f32;
        let mut factor = 1.0f32;
        let mut i = index;
        while i > 0 {
            factor /= base as f32;
            result += factor * ((i % base) as f32);
            i /= base;
        }
        result
    }
    // `frame_index + 1`: Halton(0) is 0 on both axes, which would
    // make frame 0 unjittered and waste the first sequence step.
    [
        halton(frame_index + 1, 2) - 0.5,
        halton(frame_index + 1, 3) - 0.5,
    ]
}

/// Apply a sub-pixel jitter offset (in pixels, `+x` right, `+y`
/// down — see [`halton_jitter`]) to a column-major view-projection
/// matrix. The image shifts by exactly the jitter: NDC x by
/// `2 * jitter_x / width`, NDC y by `-2 * jitter_y / height`
/// (NDC y is up, pixel y is down). Implemented as
/// `row0 += jx * row3`, `row1 += jy * row3` so it is correct for
/// perspective (where `m[15] == 0`) and orthographic (where
/// `m[15] == 1`) projections alike — adding the offset to the
/// translation column alone would be a no-op for perspective.
pub fn apply_jitter_to_view_proj(
    view_proj: [f32; 16],
    jitter_px: [f32; 2],
    width: u32,
    height: u32,
) -> [f32; 16] {
    let jx = 2.0 * jitter_px[0] / width as f32;
    let jy = -2.0 * jitter_px[1] / height as f32;
    let mut out = view_proj;
    // Column-major flat indices: row 0 = [0, 4, 8, 12],
    // row 1 = [1, 5, 9, 13], row 3 = [3, 7, 11, 15].
    out[0] += jx * view_proj[3];
    out[4] += jx * view_proj[7];
    out[8] += jx * view_proj[11];
    out[12] += jx * view_proj[15];
    out[1] += jy * view_proj[3];
    out[5] += jy * view_proj[7];
    out[9] += jy * view_proj[11];
    out[13] += jy * view_proj[15];
    out
}

/// Motion vector for one fragment, in pixels, in the convention
/// both SDKs use: current position + returned vector = position in
/// the previous frame (`previous − current`). `curr_clip` /
/// `prev_clip` are the fragment's clip-space positions this frame
/// and last frame (both already jittered). Mirrors the shader
/// computation in `shader.wgsl` (`fs_velocity`) so the
/// CPU-side tests can pin the same math. A zero `w` on either clip
/// position (a point at a camera plane) yields `(0, 0)` rather
/// than `inf`/`NaN`.
pub fn motion_vector_pixels(
    curr_clip: [f32; 4],
    prev_clip: [f32; 4],
    width: f32,
    height: f32,
) -> [f32; 2] {
    if curr_clip[3] == 0.0 || prev_clip[3] == 0.0 {
        return [0.0, 0.0];
    }
    let curr_ndc = [curr_clip[0] / curr_clip[3], curr_clip[1] / curr_clip[3]];
    let prev_ndc = [prev_clip[0] / prev_clip[3], prev_clip[1] / prev_clip[3]];
    // Pixel x is right and pixel y is DOWN, while NDC y is up —
    // hence the flipped sign on the y component.
    let mv = [
        (prev_ndc[0] - curr_ndc[0]) * width * 0.5,
        (curr_ndc[1] - prev_ndc[1]) * height * 0.5,
    ];
    [
        mv[0].clamp(-VELOCITY_CLAMP_PIXELS, VELOCITY_CLAMP_PIXELS),
        mv[1].clamp(-VELOCITY_CLAMP_PIXELS, VELOCITY_CLAMP_PIXELS),
    ]
}

/// Per-frame uniforms for the velocity computation (group 0,
/// binding 6 of the scene bind-group layout). The WGSL struct of
/// the same name in `shader.wgsl` must match this layout field
/// for field: `prev_view_proj` 0..64, `resolution` 64..72,
/// `exposure` 72..76, `_pad0` 76..80, `jitter` 80..88,
/// `_pad1` 88..96. 96 bytes total. The colour shader does not
/// read `exposure`/`jitter` (the engine has no tonemapping and
/// the jitter is already baked into the view-projection); they
/// ride along so the frame-gen parameters live in one uniform
/// block the pipeline worker can read back if it needs them.
#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct FrameGenUniforms {
    /// Previous frame's (jittered) view-projection matrix.
    pub prev_view_proj: [f32; 16],
    /// Render resolution in pixels.
    pub resolution: [f32; 2],
    /// Exposure / pre-exposure value (explicit uniform, default 1.0).
    pub exposure: f32,
    pub _pad0: f32,
    /// Camera jitter applied to this frame, in pixels.
    pub jitter: [f32; 2],
    pub _pad1: [f32; 2],
}

/// Byte size of [`FrameGenUniforms`] (96).
pub const FRAME_GEN_UNIFORMS_SIZE: usize = std::mem::size_of::<FrameGenUniforms>();

/// WGSL compute shader that extracts raw device depth into an
/// `R32Float` texture: one thread per pixel, `textureLoad` on the
/// `texture_depth_2d` (no sampler needed — depth is loaded, not
/// sampled) and a `textureStore` of the raw `0..1` value. The
/// depth attachment is `Depth24Plus`; the output is what FSR 3 /
/// DLSS-G consume as their depth input (see [`DEPTH_FORMAT`]).
pub const DEPTH_EXTRACT_SHADER: &str = r#"
@group(0) @binding(0) var depth_tex: texture_depth_2d;
@group(0) @binding(1) var out_tex: texture_storage_2d<r32float, write>;

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let dims = textureDimensions(out_tex);
    if (id.x >= dims.x || id.y >= dims.y) {
        return;
    }
    let d = textureLoad(depth_tex, vec2<i32>(id.xy), 0);
    textureStore(out_tex, vec2<i32>(id.xy), vec4<f32>(d, 0.0, 0.0, 0.0));
}
"#;

/// WGSL compute shader for the generic frame-interpolation pass
/// (NOT FSR): per-pixel linear blend of the previous and current
/// frames. `params.x` is the blend factor (0 = previous frame,
/// 1 = current frame). Motion-agnostic — no optical flow, no
/// motion-vector warping — and labelled as such everywhere it is
/// surfaced.
pub const INTERP_SHADER: &str = r#"
@group(0) @binding(0) var prev_tex: texture_2d<f32>;
@group(0) @binding(1) var curr_tex: texture_2d<f32>;
@group(0) @binding(2) var out_tex: texture_storage_2d<rgba8unorm, write>;
@group(0) @binding(3) var<uniform> params: vec4<f32>;

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let dims = textureDimensions(out_tex);
    if (id.x >= dims.x || id.y >= dims.y) {
        return;
    }
    let p = textureLoad(prev_tex, vec2<i32>(id.xy), 0);
    let c = textureLoad(curr_tex, vec2<i32>(id.xy), 0);
    textureStore(out_tex, vec2<i32>(id.xy), mix(p, c, params.x));
}
"#;

/// Generic frame interpolation on the CPU (the reference for the
/// GPU compute pass): per-pixel, per-channel linear blend of two
/// RGBA8 frames. `alpha` 0 returns the previous frame, 1 the
/// current frame, 0.5 the midpoint. Both frames must have the
/// same length (a multiple of 4 bytes); mismatched inputs are
/// an error, never a silent truncation. This is NOT FSR — it is
/// motion-agnostic blending, labelled as such.
pub fn interpolate_frames_cpu(
    prev: &[u8],
    curr: &[u8],
    alpha: f32,
) -> Result<Vec<u8>, &'static str> {
    if prev.len() != curr.len() {
        return Err("frame buffers have different lengths");
    }
    if prev.len() % 4 != 0 {
        return Err("frame buffer length is not a multiple of 4 (RGBA8)");
    }
    let a = alpha.clamp(0.0, 1.0);
    Ok(prev
        .iter()
        .zip(curr.iter())
        .map(|(p, c)| ((*p as f32) * (1.0 - a) + (*c as f32) * a).round() as u8)
        .collect())
}

/// The frame-gen state for one frame: the scene's requested mode,
/// the detected capability, and the resolved effective mode.
#[derive(Debug, Clone, Copy)]
pub struct FrameGenState {
    pub requested: FrameGenMode,
    pub caps: FrameGenCapability,
    pub effective: Option<FrameGenMode>,
}

impl FrameGenState {
    pub fn new(requested: FrameGenMode, caps: FrameGenCapability) -> Self {
        Self {
            requested,
            caps,
            effective: frame_gen_for_mode(requested, caps),
        }
    }

    /// The mode actually in effect, if any. `None` means plain
    /// rendering (off or unsupported) — never an error.
    pub fn effective(&self) -> Option<FrameGenMode> {
        self.effective
    }

    /// True when any frame generation is actually in effect.
    pub fn is_active(&self) -> bool {
        self.effective.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vendor_detection_from_pci_ids() {
        assert_eq!(
            vendor_from_id(0x1002, "AMD Radeon RX 7800 XT"),
            GpuVendor::Amd
        );
        assert_eq!(
            vendor_from_id(0x10DE, "NVIDIA GeForce RTX 3070"),
            GpuVendor::Nvidia
        );
        assert_eq!(vendor_from_id(0x8086, "Intel Arc A770"), GpuVendor::Intel);
        assert_eq!(vendor_from_id(0x1234, "Some Other GPU"), GpuVendor::Other);
        assert_eq!(vendor_from_id(0, "llvmpipe (LLVM 19)"), GpuVendor::Unknown);
    }

    #[test]
    fn vendor_detection_falls_back_to_adapter_name() {
        // Software adapters report vendor id 0; the name still
        // identifies a real GPU when one is behind them.
        assert_eq!(
            vendor_from_id(0, "AMD Radeon (TM) Graphics"),
            GpuVendor::Amd
        );
        assert_eq!(
            vendor_from_id(0, "NVIDIA GeForce RTX 4090"),
            GpuVendor::Nvidia
        );
        assert_eq!(vendor_from_id(0, "Intel(R) UHD Graphics"), GpuVendor::Intel);
        assert_eq!(
            vendor_from_id(0x10DE, "mystery"),
            GpuVendor::Nvidia,
            "id wins"
        );
    }

    #[test]
    fn frame_gen_options_label_unsupported_modes_honestly() {
        // Only FSR stays honestly unsupported. DLSS is selectable
        // wherever the capability says the plumbing is complete:
        // its label is plain (no "unsupported"/"disabled" suffix)
        // and its note carries the probe status — hardware absence
        // is an activation-time failure, not a dropdown gate.
        let caps = FrameGenCapability {
            vendor: GpuVendor::Nvidia,
            fsr_supported: false,
            dlss_supported: true,
        };
        let options = frame_gen_options(caps, DlssStatus::NoNvidiaGpu);
        assert_eq!(options.len(), 4);
        let by_mode = |m: FrameGenMode| {
            options
                .iter()
                .find(|o| o.mode == m)
                .expect("every mode has an option")
        };
        assert!(by_mode(FrameGenMode::Off).supported);
        assert!(by_mode(FrameGenMode::Auto).supported);
        assert!(!by_mode(FrameGenMode::Fsr).supported);
        assert!(by_mode(FrameGenMode::Dlss).supported);
        assert!(
            by_mode(FrameGenMode::Fsr).label.contains("unsupported"),
            "FSR label: {}",
            by_mode(FrameGenMode::Fsr).label
        );
        assert_eq!(
            by_mode(FrameGenMode::Dlss).label,
            "NVIDIA DLSS Frame Gen",
            "DLSS label must be plain, never gated: {}",
            by_mode(FrameGenMode::Dlss).label
        );
        assert!(!by_mode(FrameGenMode::Fsr).note.is_empty());
        assert!(!by_mode(FrameGenMode::Dlss).note.is_empty());
        // A capability without DLSS plumbing still reports it
        // off — the option follows the capability, not the probe.
        let none = frame_gen_options(
            FrameGenCapability::none(GpuVendor::Nvidia),
            DlssStatus::NoNvidiaGpu,
        );
        assert!(
            !none
                .iter()
                .find(|o| o.mode == FrameGenMode::Dlss)
                .expect("DLSS option exists")
                .supported
        );
        // When all FSR shader passes are loadable, the option is
        // selectable, but its note must still disclose that the
        // dispatch pipeline is not implemented yet.
        let proven = frame_gen_options(
            FrameGenCapability {
                vendor: GpuVendor::Amd,
                fsr_supported: true,
                dlss_supported: false,
            },
            DlssStatus::NoNvidiaGpu,
        );
        let fsr = proven
            .iter()
            .find(|o| o.mode == FrameGenMode::Fsr)
            .expect("FSR option exists");
        assert!(fsr.supported, "proven FSR must be selectable");
        assert_eq!(fsr.label, "AMD FSR Frame Gen");
        assert!(
            fsr.note.contains("All 17 FSR 3 chain passes load"),
            "note must describe shader-pass loadability: {}",
            fsr.note
        );
        assert!(
            fsr.note.contains("is not built yet"),
            "note must not imply end-to-end FSR is implemented: {}",
            fsr.note
        );
    }

    #[test]
    fn frame_gen_options_carry_the_real_dlss_probe_status() {
        // The DLSS option is selectable (capability says the
        // plumbing is complete) in every probe state, but its
        // note must reflect the probe instead of a generic claim:
        // a machine whose runtime loaded says so, and a machine
        // without one says so too — while always naming the
        // activation-time fallback, never pretending the mode
        // cannot be picked.
        let caps = FrameGenCapability {
            vendor: GpuVendor::Nvidia,
            fsr_supported: false,
            dlss_supported: true,
        };
        let loaded = frame_gen_options(caps, DlssStatus::LibraryLoaded);
        let dlss = loaded
            .iter()
            .find(|o| o.mode == FrameGenMode::Dlss)
            .expect("DLSS option exists");
        assert!(dlss.supported, "runtime present is selectable");
        assert_eq!(dlss.label, "NVIDIA DLSS Frame Gen");
        assert!(
            dlss.note.contains("loaded"),
            "loaded note must say the runtime loaded: {}",
            dlss.note
        );
        assert!(
            dlss.note.contains("activates DLSS"),
            "loaded note must say selection activates DLSS: {}",
            dlss.note
        );
        let missing = frame_gen_options(caps, DlssStatus::LibraryNotFound);
        let dlss = missing
            .iter()
            .find(|o| o.mode == FrameGenMode::Dlss)
            .expect("DLSS option exists");
        assert!(dlss.supported, "a missing runtime is an activation failure, not a gate");
        assert_eq!(dlss.label, "NVIDIA DLSS Frame Gen");
        assert!(
            dlss.note.contains("not found"),
            "missing note must say the runtime was not found: {}",
            dlss.note
        );
        assert!(
            dlss.note.contains("falls back to Off"),
            "missing note must name the fallback: {}",
            dlss.note
        );
        let ready = frame_gen_options(caps, DlssStatus::Ready);
        let dlss = ready
            .iter()
            .find(|o| o.mode == FrameGenMode::Dlss)
            .expect("DLSS option exists");
        assert!(dlss.supported);
        assert!(
            dlss.note.contains("active"),
            "ready note must say DLSS is active: {}",
            dlss.note
        );
    }

    #[test]
    fn generic_interpolation_blends_frames_and_rejects_mismatch() {
        let prev = vec![0u8, 0, 0, 255, 100, 100, 100, 255];
        let curr = vec![200u8, 100, 50, 255, 200, 200, 200, 255];
        assert_eq!(
            interpolate_frames_cpu(&prev, &curr, 0.0).unwrap(),
            prev,
            "alpha 0 returns the previous frame"
        );
        assert_eq!(
            interpolate_frames_cpu(&prev, &curr, 1.0).unwrap(),
            curr,
            "alpha 1 returns the current frame"
        );
        assert_eq!(
            interpolate_frames_cpu(&prev, &curr, 0.5).unwrap(),
            vec![100, 50, 25, 255, 150, 150, 150, 255],
            "alpha 0.5 is the per-channel midpoint"
        );
        assert!(interpolate_frames_cpu(&prev, &curr[..4], 0.5).is_err());
        assert!(interpolate_frames_cpu(&[1, 2, 3], &[1, 2, 3], 0.5).is_err());
    }

    #[test]
    fn capabilities_report_dlss_selectable_on_desktop_x86_64() {
        // Capability now means "plumbing complete and selectable":
        // on desktop Windows/Linux x86_64 DLSS is selectable on
        // every adapter (hardware absence is an activation-time
        // failure, not a capability lie); FSR stays unintegrated
        // everywhere. The vendor is still detected.
        let mut info = wgpu::AdapterInfo::new(wgpu::DeviceType::DiscreteGpu, wgpu::Backend::Vulkan);
        info.name = "NVIDIA GeForce RTX 3070".to_string();
        info.vendor = 0x10DE;
        info.device = 0x2484;
        info.driver = "NVIDIA".to_string();
        let caps = detect_capabilities(&info, &FsrSupport::unavailable(&["no device probe ran"]));
        assert_eq!(caps.vendor, GpuVendor::Nvidia);
        assert!(!caps.fsr_supported, "FSR is not integrated");
        assert_eq!(
            caps.dlss_supported,
            cfg!(all(
                any(target_os = "windows", target_os = "linux"),
                target_arch = "x86_64"
            )),
            "DLSS is selectable exactly where NGX ships a driver core"
        );
    }

    #[test]
    fn fsr3_pass_table_has_all_37_passes() {
        // The vendored set: 11 frame-interpolation + 7 optical-flow
        // + 9 FSR 2 upscaler + 10 FSR 3 upscaler passes.
        assert_eq!(FSR3_PASSES.len(), 37, "vendored FSR 3 pass count");
        let mut names: Vec<&str> = FSR3_PASSES.iter().map(|(n, _)| *n).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), 37, "pass names must be unique");
        for (name, bytes) in FSR3_PASSES {
            assert!(!bytes.is_empty(), "{name}: SPIR-V is empty");
            assert_eq!(
                bytes.len() % 4,
                0,
                "{name}: SPIR-V length is not a multiple of 4"
            );
            let magic =
                u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            assert_eq!(
                magic, 0x0723_0203,
                "{name}: bad SPIR-V magic {magic:#x}"
            );
        }
    }

    #[test]
    fn fsr3_unknown_pass_returns_none() {
        assert!(fsr3_spirv("not_a_pass").is_none());
        assert!(fsr3_spirv("").is_none());
        assert!(fsr3_spirv("ffx_opticalflow_prepare_luma_pass ").is_none());
    }

    #[test]
    fn fsr3_prepare_luma_cb_layout() {
        let cb = fsr3_prepare_luma_cb(1920, 1080, 7);
        assert_eq!(cb.len(), FSR3_PREPARE_LUMA_CB_SIZE);
        let words: Vec<u32> = cb
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        assert_eq!(
            words,
            [1920, 1080, 0, 1, 7, 0, 0, f32::to_bits(1.0)],
            "cbOF layout: resolution, pyramid level/count, frame index, transfer 0, min/max luminance"
        );
    }

    #[test]
    fn fsr3_cb_of_full_matches_prepare_luma() {
        // The general cbOF builder must reproduce the level-0
        // special case byte for byte.
        assert_eq!(
            fsr3_cb_of_full(1920, 1080, 0, 1, 7, 0, (0.0, 1.0)),
            fsr3_prepare_luma_cb(1920, 1080, 7)
        );
        // A level-2 entry: level/count/frame/transfer in place.
        let cb = fsr3_cb_of_full(960, 540, 2, 7, 3, 2, (0.0, 80.0));
        let words: Vec<u32> = cb
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        assert_eq!(
            words,
            [
                960,
                540,
                2,
                7,
                3,
                2,
                f32::to_bits(0.0),
                f32::to_bits(80.0)
            ]
        );
    }

    #[test]
    fn spd_setup_values() {
        // ffxSpdSetup: mips = min(floor(log2(max(W,H))), 12),
        // dispatch = ceil(W/64) x ceil(H/64).
        let s = spd_setup(1920, 1080);
        assert_eq!(s.mips, 10); // floor(log2(1920)) = 10
        assert_eq!(s.dispatch, (30, 17));
        assert_eq!(s.num_work_groups, 30 * 17);
        assert_eq!(s.work_group_offset, (0, 0));
        assert_eq!(spd_setup(64, 64).mips, 6);
        assert_eq!(spd_setup(8192, 8192).mips, 12); // capped
        assert_eq!(spd_setup(1, 1).mips, 0);
        // cbInpaintingPyramid packs mips / count / offset.
        let cb = fsr3_cb_inpainting_pyramid(s);
        let words: Vec<u32> = cb
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        assert_eq!(words, [10, 30 * 17, 0, 0]);
    }

    #[test]
    fn fsr3_rejected_passes_are_covered_by_patch_or_passthrough() {
        // Static partition check (no device needed): every
        // naga-rejected pass is covered by exactly one escape
        // route, and the routes cover nothing else.
        assert_eq!(FSR3_PATCHED_PASSES.len(), 8);
        assert_eq!(FSR3_PASSTHROUGH_PASSES.len(), 11);
        assert_eq!(FSR3_PIPELINE_PASSTHROUGH_PASSES.len(), 6);
        for (name, _) in FSR3_WGPU_REJECTED_PASSES {
            let patched = FSR3_PATCHED_PASSES.contains(name);
            let passthrough = FSR3_PASSTHROUGH_PASSES.contains(name);
            assert!(
                patched ^ passthrough,
                "{name}: rejected pass must be covered by exactly one escape route"
            );
        }
        for name in FSR3_PATCHED_PASSES {
            assert!(
                !FSR3_WGPU_LOADABLE_PASSES.contains(name) || *name == "ffx_frameinterpolation_setup_pass",
                "{name}: patched pass must be rejected, except the setup pass which also loads unpatched with the feature"
            );
        }
        for name in FSR3_PASSTHROUGH_PASSES {
            assert!(
                !FSR3_WGPU_LOADABLE_PASSES.contains(name),
                "{name}: passthrough pass must be rejected by naga"
            );
        }
    }

    #[test]
    fn fsr3_missing_inputs_name_the_remaining_blockers() {
        // The per-frame inputs (motion vectors, depth, exposure)
        // are produced by every render now, and every chain pass
        // loads on a feature-enabled device — so the list must
        // NOT claim inputs or passes as missing anymore. What is
        // still genuinely absent is the pipeline module that
        // dispatches the chain, and then swapchain pacing. If
        // the list ever goes empty while FSR still cannot
        // present, this test must be updated to say why.
        assert!(!FSR3_MISSING_INPUTS.is_empty());
        let joined = FSR3_MISSING_INPUTS.join("\n");
        assert!(
            !joined.contains("motion vector"),
            "motion vectors are produced now: {joined}"
        );
        assert!(
            !joined.contains("exposure"),
            "exposure is produced now: {joined}"
        );
        assert!(
            joined.contains("FsrPipeline"),
            "the list must name the unbuilt pipeline module: {joined}"
        );
        assert!(
            joined.contains("swapchain"),
            "the list must name the remaining presentation blocker: {joined}"
        );
    }

    #[test]
    fn halton_jitter_is_deterministic_bounded_and_known() {
        // Halton(2, 3), minus 0.5: frame 0 = (1/2 - 1/2,
        // 1/3 - 1/2) = (0, -1/6); frame 1 = (1/4 - 1/2,
        // 2/3 - 1/2) = (-0.25, 1/6); frame 2 = (3/4 - 1/2,
        // 1/9 - 1/2) = (0.25, -7/18).
        let approx = |a: f32, b: f32| (a - b).abs() < 1e-6;
        let j0 = halton_jitter(0);
        assert!(approx(j0[0], 0.0) && approx(j0[1], -1.0 / 6.0), "frame 0: {j0:?}");
        let j1 = halton_jitter(1);
        assert!(approx(j1[0], -0.25) && approx(j1[1], 1.0 / 6.0), "frame 1: {j1:?}");
        let j2 = halton_jitter(2);
        assert!(
            approx(j2[0], 0.25) && approx(j2[1], -7.0 / 18.0),
            "frame 2: {j2:?}"
        );
        for frame in 0..512u64 {
            let j = halton_jitter(frame);
            assert!(
                (-0.5..0.5).contains(&j[0]) && (-0.5..0.5).contains(&j[1]),
                "frame {frame} jitter out of range: {j:?}"
            );
            assert_eq!(j, halton_jitter(frame), "frame {frame} not deterministic");
        }
    }

    #[test]
    fn apply_jitter_shifts_the_projected_image_by_exactly_the_jitter() {
        // Project a point with a perspective view-projection,
        // then with the jittered one: the NDC position must move
        // by exactly (2*jx/width, -2*jy/height).
        use crate::math::Mat4;
        let view = Mat4::look_at([0.0, 0.0, 5.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0]);
        let proj = Mat4::perspective(std::f32::consts::FRAC_PI_2, 1.0, 1.0, 10.0);
        let vp = proj.mul(&view);
        let project = |m: &Mat4, p: [f32; 3]| -> [f32; 2] {
            let x = m.0[0] * p[0] + m.0[4] * p[1] + m.0[8] * p[2] + m.0[12];
            let y = m.0[1] * p[0] + m.0[5] * p[1] + m.0[9] * p[2] + m.0[13];
            let w = m.0[3] * p[0] + m.0[7] * p[1] + m.0[11] * p[2] + m.0[15];
            [x / w, y / w]
        };
        let point = [0.3, -0.2, 1.0];
        let base = project(&vp, point);
        // Jitter (2 px right, -1 px up) on a 200x100 target:
        // NDC shift (2*2/200, -2*(-1)/100) = (0.02, 0.02).
        let jittered = Mat4(apply_jitter_to_view_proj(vp.0, [2.0, -1.0], 200, 100));
        let shifted = project(&jittered, point);
        assert!(
            (shifted[0] - base[0] - 0.02).abs() < 1e-6,
            "x shift: {base:?} -> {shifted:?}"
        );
        assert!(
            (shifted[1] - base[1] - 0.02).abs() < 1e-6,
            "y shift: {base:?} -> {shifted:?}"
        );
        // Zero jitter is the identity.
        assert_eq!(apply_jitter_to_view_proj(vp.0, [0.0, 0.0], 200, 100), vp.0);
    }

    #[test]
    fn motion_vector_pixels_points_from_current_to_previous() {
        // A point at NDC (0, 0) now and NDC (0.1, 0.2) last frame
        // on a 100x100 target: it was 5 px to the right and 10 px
        // UP on screen (NDC y is up, pixel y is down), so the
        // motion vector is (+5, -10).
        let mv = motion_vector_pixels([0.0, 0.0, -5.0, 5.0], [0.5, 1.0, -5.0, 5.0], 100.0, 100.0);
        assert!((mv[0] - 5.0).abs() < 1e-5, "mv.x: {mv:?}");
        assert!((mv[1] + 10.0).abs() < 1e-5, "mv.y: {mv:?}");
        // Identical clip positions: exactly zero (the static-scene
        // case the renderer must produce).
        assert_eq!(
            motion_vector_pixels([1.0, 2.0, -3.0, 4.0], [1.0, 2.0, -3.0, 4.0], 100.0, 100.0),
            [0.0, 0.0]
        );
        // Degenerate w: (0, 0), never inf/NaN.
        let mv = motion_vector_pixels([0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 1.0, 1.0], 100.0, 100.0);
        assert_eq!(mv, [0.0, 0.0]);
        assert!(mv.iter().all(|v| v.is_finite()));
        // Absurd reprojection clamps instead of overflowing f16.
        let mv = motion_vector_pixels(
            [0.0, 0.0, -1.0, 1.0],
            [1.0e6, 0.0, -1.0, 1.0],
            100.0,
            100.0,
        );
        assert_eq!(mv[0], VELOCITY_CLAMP_PIXELS);
        assert!(mv.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn frame_gen_uniforms_layout_matches_the_wgsl_struct() {
        // 96 bytes: prev_view_proj 0..64, resolution 64..72,
        // exposure 72..76, pad 76..80, jitter 80..88, pad 88..96.
        assert_eq!(FRAME_GEN_UNIFORMS_SIZE, 96);
        assert_eq!(std::mem::size_of::<FrameGenUniforms>(), 96);
        let uniforms = FrameGenUniforms {
            prev_view_proj: [1.0; 16],
            resolution: [640.0, 480.0],
            exposure: 2.5,
            _pad0: 0.0,
            jitter: [0.25, -0.125],
            _pad1: [0.0; 2],
        };
        let bytes: [u8; 96] = bytemuck::cast(uniforms);
        let words: Vec<f32> = bytes
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        assert_eq!(words[0], 1.0, "prev_view_proj starts at byte 0");
        assert_eq!(words[16], 640.0, "resolution.x at byte 64");
        assert_eq!(words[17], 480.0, "resolution.y at byte 68");
        assert_eq!(words[18], 2.5, "exposure at byte 72");
        assert_eq!(words[20], 0.25, "jitter.x at byte 80");
        assert_eq!(words[21], -0.125, "jitter.y at byte 84");
    }

    #[test]
    fn velocity_and_depth_formats_match_both_sdks() {
        // FSR 3 loads motion vectors as float4 (.xy used) and
        // depth as float; DLSS-G takes R16G16_FLOAT motion vectors
        // and R32_FLOAT depth. The renderer must emit exactly these.
        assert_eq!(VELOCITY_FORMAT, wgpu::TextureFormat::Rg16Float);
        assert_eq!(DEPTH_FORMAT, wgpu::TextureFormat::R32Float);
    }

    #[test]
    fn transpose_4x4_swaps_rows_and_columns() {
        // Row-major input (rows read left to right): transposing
        // twice is the identity, and element [row][col] lands at
        // [col][row].
        let m: [f32; 16] = [
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0, 13.0, 14.0, 15.0,
            16.0,
        ];
        let t = transpose_4x4(m);
        assert_eq!(
            t,
            [1.0, 5.0, 9.0, 13.0, 2.0, 6.0, 10.0, 14.0, 3.0, 7.0, 11.0, 15.0, 4.0, 8.0, 12.0, 16.0]
        );
        assert_eq!(transpose_4x4(t), m, "transpose is its own inverse");
    }

    #[test]
    fn vk_format_mapping_matches_the_dlss_workers_values() {
        // The values the DLSS worker documents in dlss.rs
        // (43 = R8G8B8A8_SRGB, 50 = B8G8R8A8_SRGB, 97 =
        // R16G16B16A16_SFLOAT, 37 = R8G8B8A8_UNORM) plus the two
        // frame-gen formats (83 = R16G16_SFLOAT, 100 =
        // R32_SFLOAT) — via ash constants, not literals.
        assert_eq!(
            vk_format_for(wgpu::TextureFormat::Rgba8UnormSrgb),
            Some(43)
        );
        assert_eq!(
            vk_format_for(wgpu::TextureFormat::Bgra8UnormSrgb),
            Some(50)
        );
        assert_eq!(vk_format_for(wgpu::TextureFormat::Rgba8Unorm), Some(37));
        assert_eq!(vk_format_for(wgpu::TextureFormat::Rg16Float), Some(83));
        assert_eq!(vk_format_for(wgpu::TextureFormat::R32Float), Some(100));
        assert_eq!(
            vk_format_for(wgpu::TextureFormat::Depth24Plus),
            None,
            "depth-stencil formats have no NGX colour meaning"
        );
        assert_eq!(
            vk_format_for(wgpu::TextureFormat::Bc1RgbaUnorm),
            None,
            "compressed formats have no NGX meaning"
        );
    }

    #[test]
    fn effective_mode_resolves_from_capability() {
        let caps = FrameGenCapability::none(GpuVendor::Nvidia);
        for mode in [
            FrameGenMode::Off,
            FrameGenMode::Auto,
            FrameGenMode::Fsr,
            FrameGenMode::Dlss,
        ] {
            let state = FrameGenState::new(mode, caps);
            assert_eq!(
                state.effective(),
                None,
                "mode {mode:?} must resolve to off with no capability"
            );
            assert!(!state.is_active());
        }
        // FSR alone: Auto and forced FSR both resolve to FSR.
        let fsr_only = FrameGenCapability {
            vendor: GpuVendor::Amd,
            fsr_supported: true,
            dlss_supported: false,
        };
        assert_eq!(
            FrameGenState::new(FrameGenMode::Auto, fsr_only).effective(),
            Some(FrameGenMode::Fsr)
        );
        assert_eq!(
            FrameGenState::new(FrameGenMode::Fsr, fsr_only).effective(),
            Some(FrameGenMode::Fsr)
        );
        assert_eq!(
            FrameGenState::new(FrameGenMode::Dlss, fsr_only).effective(),
            None,
            "forced DLSS without DLSS support must never be faked"
        );
        // The resolution logic itself (engine-core) prefers DLSS on
        // NVIDIA when the capability exists — the pure resolver
        // does not activate anything; activation (and its
        // fallback) lives in `Renderer::resolve_frame_gen`.
        let rtx = FrameGenCapability {
            vendor: GpuVendor::Nvidia,
            fsr_supported: true,
            dlss_supported: true,
        };
        assert_eq!(
            FrameGenState::new(FrameGenMode::Auto, rtx).effective(),
            Some(FrameGenMode::Dlss)
        );
        assert_eq!(
            FrameGenState::new(
                FrameGenMode::Dlss,
                FrameGenCapability::none(GpuVendor::Nvidia)
            )
            .effective(),
            None,
            "forced DLSS without support must never be faked"
        );
    }
}
