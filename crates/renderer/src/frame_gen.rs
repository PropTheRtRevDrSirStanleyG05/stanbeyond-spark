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
//! ## What is real in v0.1
//! * Vendor detection from the wgpu adapter info (PCI vendor id,
//!   with a name fallback) — [`vendor_from_id`].
//! * Capability plumbing: [`FrameGenCapability`] detection,
//!   [`FrameGenState::effective`] resolution, the dropdown values
//!   (see the editor's `FRAME_GEN_MODE_OPTIONS`), and the
//!   scene-level `Scene.frame_gen` setting. Proven by the tests in
//!   this module.
//!
//! ## What is stubbed in v0.1 (honest status)
//! * **AMD FSR Frame Generation does NOT generate frames in v0.1.**
//!   `fsr_supported` is `false` on every adapter: the FSR 3 /
//!   FidelityFX frame-gen compute shaders (optical flow + frame
//!   interpolation dispatch) are not integrated into the wgpu
//!   pipeline yet. The scaffold is the detection + resolution +
//!   dropdown plumbing above, plus the integration points named
//!   below. FSR is GPUOpen open source (MIT licence — see README);
//!   integrating it means vendoring the FidelityFX FSR 3 shaders
//!   and driving them from a wgpu compute pass, which is a later
//!   phase, not a flag flip.
//! * **NVIDIA DLSS Frame Generation does NOT generate frames in
//!   v0.1.** `dlss_supported` is `false` on every adapter: the
//!   NVIDIA DLSS SDK is not vendored or linked, and this VM has no
//!   RTX hardware to test it on. DLSS needs the proprietary NVIDIA
//!   DLSS SDK (see README for the licence terms) + an RTX GPU +
//!   the NGX runtime; claiming it works without all three would be
//!   fake. The scaffold is the same detection + resolution +
//!   dropdown plumbing, plus the documented SDK requirement.
//! * **Per-vendor, per-platform status (v0.1):** desktop
//!   Windows/Linux — detection works, effective mode is always
//!   off (both `*_supported` are false); Android / HTML — off
//!   (no frame gen; the fallback is plain rendering). No platform
//!   generates interpolated frames in v0.1.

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

/// Detect frame-generation capability from the wgpu adapter info.
///
/// v0.1: both `fsr_supported` and `dlss_supported` are always
/// `false` — neither SDK is integrated (see module docs). The vendor
/// is real and drives the dropdown labelling + the Auto preference
/// order, so the plumbing is testable end to end even though the
/// effective mode is always off in v0.1.
pub fn detect_capabilities(info: &wgpu::AdapterInfo) -> FrameGenCapability {
    FrameGenCapability {
        vendor: vendor_from_id(info.vendor, &info.name),
        fsr_supported: false,
        dlss_supported: false,
    }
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
    fn v01_capabilities_report_no_frame_gen_anywhere() {
        // Honest v0.1 status: neither SDK is integrated, so both
        // flags are false on every adapter. The vendor is still
        // detected.
        let mut info = wgpu::AdapterInfo::new(wgpu::DeviceType::DiscreteGpu, wgpu::Backend::Vulkan);
        info.name = "NVIDIA GeForce RTX 3070".to_string();
        info.vendor = 0x10DE;
        info.device = 0x2484;
        info.driver = "NVIDIA".to_string();
        let caps = detect_capabilities(&info);
        assert_eq!(caps.vendor, GpuVendor::Nvidia);
        assert!(!caps.fsr_supported, "FSR is not integrated in v0.1");
        assert!(!caps.dlss_supported, "DLSS SDK is not integrated in v0.1");
    }

    #[test]
    fn effective_mode_is_always_off_in_v01() {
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
                "mode {mode:?} must resolve to off in v0.1"
            );
            assert!(!state.is_active());
        }
        // The resolution logic itself (engine-core) prefers DLSS on
        // NVIDIA when the capability exists — the renderer just
        // reports that it does not exist yet in v0.1.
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
