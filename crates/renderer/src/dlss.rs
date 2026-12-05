//! NVIDIA DLSS Frame Generation — NGX runtime loader + session (v0.1.1).
//!
//! The DLSS SDK is **not** vendored in this tree: NVIDIA's RTX
//! SDKs Licence §4(b) forbids distributing the runtimes as a
//! stand-alone product, and a public repo exposes them as
//! one-click downloads. Instead the runtime is fetched on
//! demand from the official NVIDIA DLSS release (SDK
//! **310.9.16**, public GitHub repo
//! https://github.com/NVIDIA/DLSS — no payment, no account, no
//! developer-portal login), verified against a pinned SHA-256,
//! and stored in the app's per-user data directory — see
//! [`crate::dlss_download`]. This module loads the runtime
//! **dynamically at runtime** — `dlopen` / `LoadLibrary` via
//! `libloading`, no link-time dependency, no `build.rs`, no
//! build-time reference to `vendor/dlss/`. When no runtime is
//! present anywhere the loader reports
//! [`DlssStatus::LibraryNotFound`] and frame generation stays
//! off, exactly as on a machine without an RTX GPU.
//!
//! Developers may still re-vendor a local copy under
//! `vendor/dlss/lib/<platform>/rel/` (see
//! `vendor/dlss/README.md`); the loader checks the downloaded
//! location first, then the vendored copy, then the system
//! library path.
//!
//! ## Two libraries, not one — read this before touching the FFI
//!
//! NGX has **two** layers, and the SDK headers declare the same
//! function names with different signatures in each (see
//! `nvsdk_ngx_vk.h`: "Functions under the same name and different
//! function signatures exist between the NGX SDK, NGX Core
//! (driver), and NGX Snippets"):
//!
//! * **The NGX core** — the app-facing API. On Linux it ships
//!   with the NVIDIA display driver as `libnvidia-ngx.so.1`
//!   (driver README, "Listing of Installed Components": "NGX
//!   (`/usr/lib/libnvidia-ngx.so.<driver version>`) ... NGX is a
//!   collection of software which provides AI features to
//!   applications"); on Windows it is `nvngx.dll`. It exports the
//!   SDK-facing entry points: `NVSDK_NGX_VULKAN_Init_with_ProjectID`
//!   (11 args), `NVSDK_NGX_VULKAN_AllocateParameters`,
//!   `NVSDK_NGX_VULKAN_GetFeatureRequirements`, `CreateFeature`,
//!   `EvaluateFeature`, `ReleaseFeature`, `Shutdown1`, and the
//!   `NVSDK_NGX_Parameter_Set*` helpers. The app calls **these**.
//!   [`DlssCoreLoader`] loads this library; [`DlssSession`] drives
//!   it.
//! * **The DLSS-G feature snippet** — the vendored
//!   `libnvidia-ngx-dlssg.so.310.9.16` / `nvngx_dlssg.dll`. It is
//!   the *feature implementation*, loaded by the core (told where
//!   to find it through [`NgxFeatureCommonInfo`]). The app must
//!   NOT call its entry points directly. Verified against the
//!   vendored binary with `nm -D` + `objdump -d` (2026-12-05):
//!   * it exports **no** `AllocateParameters` /
//!     `DestroyParameters` / `GetParameters` / `Parameter_Set*` —
//!     there is no way to obtain an `NVSDK_NGX_Parameter*` from
//!     the snippet alone, which is why the core is required;
//!   * its plain `NVSDK_NGX_VULKAN_Init` is a **stub**:
//!     `mov $0xbad00001, %eax; ret` — it unconditionally returns
//!     `NVSDK_NGX_Result_FAIL_FeatureNotSupported` (same for
//!     `NVSDK_NGX_CUDA_Init`). The real init entry points in the
//!     snippet are `Init_Ext` / `Init_Ext2`, which are core-facing;
//!   * `CreateFeature`, `EvaluateFeature`,
//!     `GetFeatureRequirements`, `ReleaseFeature`, `Shutdown(1)`,
//!     `GetScratchBufferSize` and `PopulateParameters_Impl` are
//!     real implementations (the core calls them, not the app).
//!   [`DlssLoader`] therefore exists only as the **probe**: it
//!   proves the vendored feature runtime is intact and its symbols
//!   resolve. It is never a session.
//!
//! ## What is real in this build
//!
//! * Dynamic loading of the NGX DLSS-G snippet (downloaded at
//!   runtime from NVIDIA's official release — see
//!   [`crate::dlss_download`] — or a locally re-vendored copy)
//!   and resolution of its Vulkan entry points ([`DlssLoader`]).
//! * Dynamic loading of the driver NGX core and resolution of the
//!   app-facing entry points ([`DlssCoreLoader`]).
//! * A real activation state machine ([`DlssSession::activate`]):
//!   core load → `Init_with_ProjectID` (project id
//!   [`SPARK_NGX_PROJECT_ID`], engine type CUSTOM — no
//!   NVIDIA-issued application id is needed; see the header docs
//!   for `NVSDK_NGX_VULKAN_Init_with_ProjectID`) →
//!   `GetFeatureRequirements` (feature id 11) →
//!   `AllocateParameters` → create-time parameters →
//!   `CreateFeature` on a dedicated Vulkan command buffer
//!   (allocated from the wgpu device through `ash`, submitted on
//!   the engine's own queue) → per-frame `EvaluateFeature` driven
//!   from [`DlssFrameInputs`]. Every step can fail, and every
//!   failure is a [`DlssError`] naming the step and the reason.
//! * Honest fallback: on ANY failure the session never exists,
//!   the renderer falls back to Off (or FSR when the mode is
//!   Auto and FSR is proven), the failure text is surfaced
//!   through the renderer status, and nothing panics or pretends
//!   DLSS is running.
//!
//! ## What is still NOT proven
//!
//! NGX init, feature creation, and a generated frame have never
//! run anywhere for this engine — this VM has no NVIDIA GPU and
//! no NVIDIA driver, so the core library is absent here and
//! activation fails cleanly at the first step. Proving it needs
//! an RTX GPU + driver on a real machine (Stanley's RTX 3070).
//! See the module docs in [`crate::frame_gen`] for the
//! per-frame inputs contract: the inputs worker produces the
//! motion vectors / depth / HUD-less colour the session
//! consumes through [`DlssFrameInputs`].
//!
//! ## Licence
//!
//! The DLSS runtimes are NVIDIA proprietary software under the
//! NVIDIA RTX SDKs License (`vendor/dlss/LICENSE.txt`), NOT
//! under this repo's MIT licence. They are **not** shipped in
//! this repo: §1(c) permits distributing them incorporated in
//! object code format into an application, but §4(b) forbids
//! distributing them as a stand-alone product, and a public
//! repo exposes them as one-click downloads. Instead the app
//! downloads them at runtime from NVIDIA's official DLSS
//! release (SDK 310.9.16), verified against a pinned SHA-256
//! — see [`crate::dlss_download`] and `vendor/dlss/README.md`.
//! Supplement §1 limits DLSS use to systems with NVIDIA GPUs
//! (enforced by [`probe_dlss`]); supplement §4 requires notifying
//! NVIDIA before any commercial release of an application that
//! incorporates the SDK, and supplement §7.1(b) requires NVIDIA
//! trademark attribution on splash screens / about box / credits
//! — both still open items for Stanley, recorded in
//! `vendor/dlss/README.md`. No SDK headers are vendored: the
//! entry points below are clean-room FFI declarations against
//! the public NGX ABI (SDK 310.9.16 headers, fetched from the
//! public repo for verification; the declarations themselves
//! are written here, not copied).

use engine_core::GpuVendor;
#[cfg(not(target_family = "wasm"))]
use ash::vk::Handle as _;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------
// NGX result codes (nvsdk_ngx_defs.h, SDK 310.9.16).
//
// NOTE: success is 0x1, NOT 0. An earlier version of this module
// declared NGX_SUCCESS = 0, which would have treated every NGX
// failure code whose low bits are 0 as success and every real
// success as failure. The SDK's own test is
// `NVSDK_NGX_SUCCEED(v) == ((v & 0xFFF00000) != 0xBAD00000)`.
// ---------------------------------------------------------------------

/// The NGX result type (`NVSDK_NGX_Result`): an `i32`.
pub type NgxResult = i32;

/// `NVSDK_NGX_Result_Success` — 0x1, NOT 0 (see above).
pub const NGX_SUCCESS: NgxResult = 0x1;

/// `NVSDK_NGX_Result_Fail` — the base failure code.
pub const NGX_FAIL: NgxResult = 0xBAD0_0000u32 as NgxResult;
/// `NVSDK_NGX_Result_FAIL_FeatureNotSupported`.
pub const NGX_FAIL_FEATURE_NOT_SUPPORTED: NgxResult = 0xBAD0_0001u32 as NgxResult;
/// `NVSDK_NGX_Result_FAIL_PlatformError`.
pub const NGX_FAIL_PLATFORM_ERROR: NgxResult = 0xBAD0_0002u32 as NgxResult;
/// `NVSDK_NGX_Result_FAIL_FeatureAlreadyExists`.
pub const NGX_FAIL_FEATURE_ALREADY_EXISTS: NgxResult = 0xBAD0_0003u32 as NgxResult;
/// `NVSDK_NGX_Result_FAIL_FeatureNotFound`.
pub const NGX_FAIL_FEATURE_NOT_FOUND: NgxResult = 0xBAD0_0004u32 as NgxResult;
/// `NVSDK_NGX_Result_FAIL_InvalidParameter`.
pub const NGX_FAIL_INVALID_PARAMETER: NgxResult = 0xBAD0_0005u32 as NgxResult;
/// `NVSDK_NGX_Result_FAIL_ScratchBufferTooSmall`.
pub const NGX_FAIL_SCRATCH_BUFFER_TOO_SMALL: NgxResult = 0xBAD0_0006u32 as NgxResult;
/// `NVSDK_NGX_Result_FAIL_NotInitialized`.
pub const NGX_FAIL_NOT_INITIALIZED: NgxResult = 0xBAD0_0007u32 as NgxResult;
/// `NVSDK_NGX_Result_FAIL_UnsupportedInputFormat`.
pub const NGX_FAIL_UNSUPPORTED_INPUT_FORMAT: NgxResult = 0xBAD0_0008u32 as NgxResult;
/// `NVSDK_NGX_Result_FAIL_RWFlagMissing`.
pub const NGX_FAIL_RW_FLAG_MISSING: NgxResult = 0xBAD0_0009u32 as NgxResult;
/// `NVSDK_NGX_Result_FAIL_MissingInput`.
pub const NGX_FAIL_MISSING_INPUT: NgxResult = 0xBAD0_000Au32 as NgxResult;
/// `NVSDK_NGX_Result_FAIL_UnableToInitializeFeature`.
pub const NGX_FAIL_UNABLE_TO_INITIALIZE_FEATURE: NgxResult = 0xBAD0_000Bu32 as NgxResult;
/// `NVSDK_NGX_Result_FAIL_OutOfDate`.
pub const NGX_FAIL_OUT_OF_DATE: NgxResult = 0xBAD0_000Cu32 as NgxResult;
/// `NVSDK_NGX_Result_FAIL_OutOfGPUMemory`.
pub const NGX_FAIL_OUT_OF_GPU_MEMORY: NgxResult = 0xBAD0_000Du32 as NgxResult;
/// `NVSDK_NGX_Result_FAIL_UnsupportedFormat`.
pub const NGX_FAIL_UNSUPPORTED_FORMAT: NgxResult = 0xBAD0_000Eu32 as NgxResult;
/// `NVSDK_NGX_Result_FAIL_UnableToWriteToAppDataPath`.
pub const NGX_FAIL_UNABLE_TO_WRITE_TO_APP_DATA_PATH: NgxResult = 0xBAD0_000Fu32 as NgxResult;
/// `NVSDK_NGX_Result_FAIL_UnsupportedParameter`.
pub const NGX_FAIL_UNSUPPORTED_PARAMETER: NgxResult = 0xBAD0_0010u32 as NgxResult;
/// `NVSDK_NGX_Result_FAIL_Denied`.
pub const NGX_FAIL_DENIED: NgxResult = 0xBAD0_0011u32 as NgxResult;
/// `NVSDK_NGX_Result_FAIL_NotImplemented`.
pub const NGX_FAIL_NOT_IMPLEMENTED: NgxResult = 0xBAD0_0012u32 as NgxResult;

/// The SDK's own success test: `NVSDK_NGX_SUCCEED(value)`.
pub fn ngx_succeeded(result: NgxResult) -> bool {
    (result as u32 & 0xFFF0_0000) != 0xBAD0_0000
}

/// One-line name for an NGX result code, for error messages.
/// Unknown codes render as hex.
pub fn ngx_result_name(result: NgxResult) -> String {
    let name = match result {
        NGX_SUCCESS => "Success",
        NGX_FAIL => "Fail",
        NGX_FAIL_FEATURE_NOT_SUPPORTED => "FAIL_FeatureNotSupported",
        NGX_FAIL_PLATFORM_ERROR => "FAIL_PlatformError",
        NGX_FAIL_FEATURE_ALREADY_EXISTS => "FAIL_FeatureAlreadyExists",
        NGX_FAIL_FEATURE_NOT_FOUND => "FAIL_FeatureNotFound",
        NGX_FAIL_INVALID_PARAMETER => "FAIL_InvalidParameter",
        NGX_FAIL_SCRATCH_BUFFER_TOO_SMALL => "FAIL_ScratchBufferTooSmall",
        NGX_FAIL_NOT_INITIALIZED => "FAIL_NotInitialized",
        NGX_FAIL_UNSUPPORTED_INPUT_FORMAT => "FAIL_UnsupportedInputFormat",
        NGX_FAIL_RW_FLAG_MISSING => "FAIL_RWFlagMissing",
        NGX_FAIL_MISSING_INPUT => "FAIL_MissingInput",
        NGX_FAIL_UNABLE_TO_INITIALIZE_FEATURE => "FAIL_UnableToInitializeFeature",
        NGX_FAIL_OUT_OF_DATE => "FAIL_OutOfDate",
        NGX_FAIL_OUT_OF_GPU_MEMORY => "FAIL_OutOfGPUMemory",
        NGX_FAIL_UNSUPPORTED_FORMAT => "FAIL_UnsupportedFormat",
        NGX_FAIL_UNABLE_TO_WRITE_TO_APP_DATA_PATH => "FAIL_UnableToWriteToAppDataPath",
        NGX_FAIL_UNSUPPORTED_PARAMETER => "FAIL_UnsupportedParameter",
        NGX_FAIL_DENIED => "FAIL_Denied",
        NGX_FAIL_NOT_IMPLEMENTED => "FAIL_NotImplemented",
        _ => return format!("NGX result {result:#x}"),
    };
    name.to_string()
}

/// The DLSS SDK version vendored in `vendor/dlss/`.
pub const DLSS_SDK_VERSION: &str = "310.9.16";

/// NGX API version expected by the vendored runtime
/// (`NVSDK_NGX_VERSION_API_MACRO`, NGX 1.5.0).
pub const NGX_API_VERSION: u32 = 0x0000_0015;

/// The NGX feature id for DLSS Frame Generation
/// (`NVSDK_NGX_Feature_FrameGeneration`).
pub const NGX_FEATURE_FRAME_GENERATION: i32 = 11;

/// The NGX engine type for an engine NVIDIA does not list
/// (`NVSDK_NGX_ENGINE_TYPE_CUSTOM` = 0).
pub const NGX_ENGINE_TYPE_CUSTOM: i32 = 0;

/// STANBEYOND Spark's NGX project id (a GUID, generated
/// 2026-12-05 for this engine; it is an identifier, not a
/// credential — NGX requires a GUID-like project id when the
/// application has no NVIDIA-issued application id, per the
/// `NVSDK_NGX_VULKAN_Init_with_ProjectID` docs: "For other
/// engines, use NVSDK_NGX_EngineType CUSTOM. The driver will
/// validate that the Project ID is GUID-like"). Stable: never
/// change it, or NGX treats the app as a different project
/// (OTA updates / per-app customisations key off it). If
/// NVIDIA ever issues a numeric application id for Spark,
/// switch the session to `NVSDK_NGX_VULKAN_Init` with that id
/// instead — do not invent a numeric id.
pub const SPARK_NGX_PROJECT_ID: &str = "f0b7b36a-9296-4ca7-8a36-01537843e295";

/// Engine version string passed to NGX at init (the renderer
/// crate version — NGX records it with the project id).
pub const SPARK_NGX_ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// `wchar_t` as NGX sees it: UTF-16 code units on Windows,
/// UTF-32 code units on Linux (`wchar_t` is 4 bytes there).
/// The application-data path and the feature search paths are
/// `wchar_t*` in the NGX ABI, so they must be encoded this way.
#[cfg(target_os = "windows")]
pub type NgxWChar = u16;
#[cfg(not(target_os = "windows"))]
pub type NgxWChar = u32;

/// Encode a Rust string as a NUL-terminated NGX wide string.
pub fn to_ngx_wide(s: &str) -> Vec<NgxWChar> {
    #[cfg(target_os = "windows")]
    {
        s.encode_utf16().chain([0]).collect()
    }
    #[cfg(not(target_os = "windows"))]
    {
        s.chars().map(|c| c as NgxWChar).chain([0]).collect()
    }
}

/// Where NGX keeps its logs / temporary files: the app's
/// config dir (`$XDG_CONFIG_HOME/stanbeyond-spark/ngx`,
/// `%APPDATA%\stanbeyond-spark\ngx`), overridable with the
/// `STANBEYOND_NGX_DATA` environment variable. Falls back to
/// `./ngx_data` when no config dir can be found. The directory
/// is created at activation time; failure to create it is a
/// clean activation error, never a panic.
pub fn ngx_data_path() -> PathBuf {
    if let Ok(overridden) = std::env::var("STANBEYOND_NGX_DATA") {
        if !overridden.trim().is_empty() {
            return PathBuf::from(overridden);
        }
    }
    if let Some(config) = dirs::config_dir() {
        return config.join("stanbeyond-spark").join("ngx");
    }
    PathBuf::from("ngx_data")
}

// ---------------------------------------------------------------------
// NGX structs (repr(C), SDK 310.9.16 headers).
//
// Layouts follow `nvsdk_ngx_defs.h` / `nvsdk_ngx_defs_vk.h`
// field-for-field; the tests assert `size_of` so a drift in
// either the header or this declaration fails loudly instead
// of silently corrupting an NGX call.
// ---------------------------------------------------------------------

/// `NVSDK_NGX_PathListInfo`: `{ wchar_t const* const* Path;
/// unsigned int Length; }` — 16 bytes.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NgxPathListInfo {
    pub path: *const *const NgxWChar,
    pub length: u32,
}

/// `NVSDK_NGX_LoggingInfo`: `{ LoggingCallback; MinimumLoggingLevel;
/// DisableOtherLoggingSinks; }` — 16 bytes. All zero here: no
/// app log callback, no level override, NGX's own log sinks stay
/// on (they write under the application-data path).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NgxLoggingInfo {
    pub logging_callback: *const core::ffi::c_void,
    pub minimum_logging_level: i32,
    pub disable_other_logging_sinks: bool,
}

/// `NVSDK_NGX_FeatureCommonInfo`: `{ PathListInfo;
/// InternalData; LoggingInfo; }` — 40 bytes. `PathListInfo`
/// tells the NGX core where to look for feature DLLs besides
/// the application folder — this is how the core finds the
/// vendored DLSS-G snippet.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NgxFeatureCommonInfo {
    pub path_list_info: NgxPathListInfo,
    pub internal_data: *mut core::ffi::c_void,
    pub logging_info: NgxLoggingInfo,
}

impl NgxFeatureCommonInfo {
    /// A common-info with no extra search paths and default
    /// logging (NGX searches the application folder only).
    pub fn empty() -> Self {
        Self {
            path_list_info: NgxPathListInfo {
                path: std::ptr::null(),
                length: 0,
            },
            internal_data: std::ptr::null_mut(),
            logging_info: NgxLoggingInfo {
                logging_callback: std::ptr::null(),
                minimum_logging_level: 0,
                disable_other_logging_sinks: false,
            },
        }
    }
}

/// Owned storage behind an [`NgxFeatureCommonInfo`]: the wide
/// search-path strings plus the pointer array must outlive the
/// NGX call that reads them. Build one, keep it alive for the
/// `Init_with_ProjectID` call, drop it after.
pub struct NgxFeatureCommonInfoOwned {
    /// Wide (NUL-terminated) search paths.
    _paths: Vec<Vec<NgxWChar>>,
    /// Pointers into `_paths`.
    _path_ptrs: Vec<*const NgxWChar>,
    /// The struct NGX reads.
    pub info: NgxFeatureCommonInfo,
}

impl NgxFeatureCommonInfoOwned {
    /// Build from a list of search directories (the vendored
    /// snippet dir first). Empty list = application folder only.
    pub fn new(paths: &[PathBuf]) -> Self {
        let mut wide: Vec<Vec<NgxWChar>> = Vec::with_capacity(paths.len());
        for p in paths {
            wide.push(to_ngx_wide(&p.to_string_lossy()));
        }
        let ptrs: Vec<*const NgxWChar> =
            wide.iter().map(|w| w.as_ptr()).collect();
        let info = if ptrs.is_empty() {
            NgxFeatureCommonInfo::empty()
        } else {
            NgxFeatureCommonInfo {
                path_list_info: NgxPathListInfo {
                    path: ptrs.as_ptr(),
                    length: ptrs.len() as u32,
                },
                internal_data: std::ptr::null_mut(),
                logging_info: NgxLoggingInfo {
                    logging_callback: std::ptr::null(),
                    minimum_logging_level: 0,
                    disable_other_logging_sinks: false,
                },
            }
        };
        // `ptrs` is moved into the struct below; the Vec move
        // does not move its heap buffer, so `info`'s pointer
        // into it stays valid for the struct's lifetime.
        Self {
            _paths: wide,
            _path_ptrs: ptrs,
            info,
        }
    }
}

/// `NVSDK_NGX_FeatureDiscoveryInfo`: `{ SDKVersion;
/// FeatureID; Identifier; ApplicationDataPath; FeatureInfo; }`
/// — 56 bytes. The identifier carries the project id
/// (`IdentifierType` 1 = Project_Id) with engine type CUSTOM.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NgxFeatureDiscoveryInfo {
    pub sdk_version: u32,
    pub feature_id: i32,
    pub identifier_type: i32,
    /// Padding to the 8-byte alignment of the union.
    pub _pad: u32,
    pub project_id: *const core::ffi::c_char,
    pub engine_type: i32,
    /// Padding to the 8-byte alignment of `engine_version`.
    pub _pad2: u32,
    pub engine_version: *const core::ffi::c_char,
    pub application_data_path: *const NgxWChar,
    pub feature_info: *const NgxFeatureCommonInfo,
}

impl NgxFeatureDiscoveryInfo {
    /// Discovery info for DLSS Frame Generation under this
    /// engine's project id. The C strings (`project_id`,
    /// `engine_version`) and the wide data path must outlive
    /// the `GetFeatureRequirements` call.
    pub fn frame_generation(
        project_id: *const core::ffi::c_char,
        engine_version: *const core::ffi::c_char,
        application_data_path: *const NgxWChar,
        feature_info: *const NgxFeatureCommonInfo,
    ) -> Self {
        Self {
            sdk_version: NGX_API_VERSION,
            feature_id: NGX_FEATURE_FRAME_GENERATION,
            identifier_type: 1, // Project_Id
            _pad: 0,
            project_id,
            engine_type: NGX_ENGINE_TYPE_CUSTOM,
            _pad2: 0,
            engine_version,
            application_data_path,
            feature_info,
        }
    }
}

/// `NVSDK_NGX_FeatureRequirement`: `{ FeatureSupported;
/// MinHWArchitecture; MinOSVersion[255]; }` — 264 bytes.
/// `FeatureSupported` is a bitfield of
/// `NVSDK_NGX_Feature_Support_Result` (0 = supported).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NgxFeatureRequirement {
    pub feature_supported: i32,
    pub min_hw_architecture: u32,
    pub min_os_version: [core::ffi::c_char; 255],
}

impl NgxFeatureRequirement {
    /// Human-readable reasons for a non-zero
    /// `feature_supported` bitfield (empty when supported).
    pub fn unsupported_reasons(&self) -> Vec<&'static str> {
        let bits = self.feature_supported;
        let mut out = Vec::new();
        if bits & 1 != 0 {
            out.push("support check not present on this system");
        }
        if bits & 2 != 0 {
            out.push("driver version unsupported (update the NVIDIA driver)");
        }
        if bits & 4 != 0 {
            out.push("adapter unsupported (needs an RTX GPU)");
        }
        if bits & 8 != 0 {
            out.push("OS version below the minimum supported");
        }
        if bits & 16 != 0 {
            out.push("feature not implemented in this NGX version");
        }
        if out.is_empty() && bits != 0 {
            out.push("unknown requirement bit set");
        }
        out
    }
}

/// `VkImageSubresourceRange` as NGX reads it (5 x u32):
/// `{ aspectMask; baseMipLevel; levelCount; baseArrayLayer;
/// layerCount; }`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct NgxImageSubresourceRange {
    pub aspect_mask: u32,
    pub base_mip_level: u32,
    pub level_count: u32,
    pub base_array_layer: u32,
    pub layer_count: u32,
}

/// `NVSDK_NGX_ImageViewInfo_VK` — 48 bytes.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NgxImageViewInfoVk {
    pub image_view: *mut core::ffi::c_void,
    pub image: *mut core::ffi::c_void,
    pub subresource_range: NgxImageSubresourceRange,
    pub format: i32,
    pub width: u32,
    pub height: u32,
}

/// `NVSDK_NGX_BufferInfo_VK` — 16 bytes.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NgxBufferInfoVk {
    pub buffer: *mut core::ffi::c_void,
    pub size_in_bytes: u32,
}

/// `NVSDK_NGX_Resource_VK` — 56 bytes: a union of the image
/// / buffer infos, then `Type` (0 = image view, 1 = buffer)
/// and `ReadWrite`. DLSS-G resources are all image views.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NgxResourceVk {
    pub image_view_info: NgxImageViewInfoVk,
    pub resource_type: i32,
    pub read_write: bool,
}

/// A Vulkan image as NGX needs it: raw `VkImage` +
/// `VkImageView` handles, the `VkFormat` value, dimensions,
/// and whether NGX may write it (the interpolated output is
/// the only write target). The inputs worker fills these from
/// the wgpu textures (`as_hal::<Vulkan>()`); this module never
/// touches wgpu itself, so the struct stays plain data.
#[derive(Debug, Clone, Copy)]
pub struct NgxImageResource {
    /// Raw `VkImage` handle (never null).
    pub image: *mut core::ffi::c_void,
    /// Raw `VkImageView` handle (never null).
    pub image_view: *mut core::ffi::c_void,
    /// Raw `VkFormat` value (0 = `VK_FORMAT_UNDEFINED`, invalid).
    /// Common values: 43 = R8G8B8A8_SRGB, 50 = B8G8R8A8_SRGB,
    /// 97 = R16G16B16A16_SFLOAT, 37 = R8G8B8A8_UNORM.
    pub format: u32,
    pub width: u32,
    pub height: u32,
    /// True only for the interpolated-output target.
    pub read_write: bool,
}

impl NgxImageResource {
    /// `true` when the handles are non-null, the format is
    /// set, and the dimensions are non-zero.
    pub fn is_valid(&self) -> bool {
        !self.image.is_null()
            && !self.image_view.is_null()
            && self.format != 0
            && self.width > 0
            && self.height > 0
    }

    /// The NGX resource struct for this image (colour aspect,
    /// mip 0, one layer — the frame-gen inputs are all plain
    /// 2D colour/depth images).
    pub fn to_ngx_resource(&self) -> NgxResourceVk {
        NgxResourceVk {
            image_view_info: NgxImageViewInfoVk {
                image_view: self.image_view,
                image: self.image,
                subresource_range: NgxImageSubresourceRange {
                    aspect_mask: 0x1, // VK_IMAGE_ASPECT_COLOR_BIT
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                },
                format: self.format as i32,
                width: self.width,
                height: self.height,
            },
            resource_type: 0, // VK_IMAGEVIEW
            read_write: self.read_write,
        }
    }

    /// Same as [`NgxImageResource::to_ngx_resource`] but with a
    /// depth aspect (for the depth input:
    /// `VK_IMAGE_ASPECT_DEPTH_BIT` = 0x2).
    pub fn to_ngx_resource_depth(&self) -> NgxResourceVk {
        let mut resource = self.to_ngx_resource();
        resource.image_view_info.subresource_range.aspect_mask = 0x2;
        resource
    }
}

// ---------------------------------------------------------------------
// NGX Vulkan entry points (clean-room FFI declarations, SDK 310.9.16).
//
// Signatures follow the SDK headers (`nvsdk_ngx_vk.h`,
// `nvsdk_ngx_defs.h`, `nvsdk_ngx_defs_vk.h`,
// `nvsdk_ngx_defs_dlssg.h`, `nvsdk_ngx_params.h`).
// Two sets exist — core (app-facing) and snippet
// (core-facing) — and they differ. See the module docs.
// ---------------------------------------------------------------------

/// `NVSDK_NGX_VULKAN_Init_with_ProjectID` (core, app-facing):
/// `(ProjectId, EngineType, EngineVersion, AppDataPath,
/// Instance, PhysicalDevice, Device, GIPA, GDPA, FeatureInfo,
/// SDKVersion)`. The way to init without an NVIDIA-issued
/// application id.
pub type NgxVulkanInitWithProjectIdFn = unsafe extern "C" fn(
    *const core::ffi::c_char,
    i32,
    *const core::ffi::c_char,
    *const NgxWChar,
    *mut core::ffi::c_void,
    *mut core::ffi::c_void,
    *mut core::ffi::c_void,
    *const core::ffi::c_void,
    *const core::ffi::c_void,
    *const NgxFeatureCommonInfo,
    u32,
) -> NgxResult;

/// `NVSDK_NGX_VULKAN_Init` (core, app-facing):
/// `(ApplicationId, AppDataPath, Instance, PhysicalDevice,
/// Device, GIPA, GDPA, FeatureInfo, SDKVersion)` — 9 args.
/// Only usable with an NVIDIA-issued numeric application id,
/// which this engine does not have; resolved for completeness
/// but never called by the session. (The SNIPPET's `Init` is
/// a different, 6-arg function — and a stub that always fails.
/// Do not confuse the two.)
pub type NgxVulkanInitFn = unsafe extern "C" fn(
    u64,
    *const NgxWChar,
    *mut core::ffi::c_void,
    *mut core::ffi::c_void,
    *mut core::ffi::c_void,
    *const core::ffi::c_void,
    *const core::ffi::c_void,
    *const NgxFeatureCommonInfo,
    u32,
) -> NgxResult;

/// `NVSDK_NGX_VULKAN_Init` (snippet, core-facing):
/// `(ApplicationId, AppDataPath, Instance, PhysicalDevice,
/// Device, SDKVersion)` — 6 args. In the vendored snippet
/// this function is a STUB that unconditionally returns
/// `FAIL_FeatureNotSupported` (verified by disassembly) —
/// resolved only so the probe can prove the symbol exists.
/// Never called.
pub type NgxVulkanSnippetInitFn = unsafe extern "C" fn(
    u64,
    *const NgxWChar,
    *mut core::ffi::c_void,
    *mut core::ffi::c_void,
    *mut core::ffi::c_void,
    u32,
) -> NgxResult;

/// `NVSDK_NGX_VULKAN_Init_Ext` (snippet, core-facing):
/// `(ApplicationId, AppDataPath, Instance, PhysicalDevice,
/// Device, SDKVersion, Parameters)` — 7 args. Real in the
/// snippet; called by the core, never by the app.
pub type NgxVulkanInitExtFn = unsafe extern "C" fn(
    u64,
    *const NgxWChar,
    *mut core::ffi::c_void,
    *mut core::ffi::c_void,
    *mut core::ffi::c_void,
    u32,
    *mut core::ffi::c_void,
) -> NgxResult;

/// `NVSDK_NGX_VULKAN_Init_Ext2` (snippet, core-facing):
/// `(ApplicationId, AppDataPath, Instance, PhysicalDevice,
/// Device, GIPA, GDPA, SDKVersion, Parameters)` — 9 args.
/// Real in the snippet; called by the core, never by the app.
pub type NgxVulkanInitExt2Fn = unsafe extern "C" fn(
    u64,
    *const NgxWChar,
    *mut core::ffi::c_void,
    *mut core::ffi::c_void,
    *mut core::ffi::c_void,
    *const core::ffi::c_void,
    *const core::ffi::c_void,
    u32,
    *mut core::ffi::c_void,
) -> NgxResult;

/// `NVSDK_NGX_VULKAN_GetFeatureRequirements` (same in both
/// layers): `(Instance, PhysicalDevice, FeatureDiscoveryInfo,
/// OutRequirements)` — 4 args. Init does NOT need to be
/// called before it.
pub type NgxVulkanGetFeatureRequirementsFn = unsafe extern "C" fn(
    *mut core::ffi::c_void,
    *mut core::ffi::c_void,
    *const NgxFeatureDiscoveryInfo,
    *mut NgxFeatureRequirement,
) -> NgxResult;

/// `NVSDK_NGX_VULKAN_CreateFeature` (same in both layers):
/// `(CmdBuffer, FeatureID, Parameters, OutHandle)`. The
/// command buffer must be open and recording — the session
/// allocates a dedicated one for this.
pub type NgxVulkanCreateFeatureFn = unsafe extern "C" fn(
    *mut core::ffi::c_void,
    i32,
    *mut core::ffi::c_void,
    *mut *mut core::ffi::c_void,
) -> NgxResult;

/// `NVSDK_NGX_VULKAN_CreateFeature1`: `(Device, CmdBuffer,
/// FeatureID, Parameters, OutHandle)` — the multi-device
/// variant. Unused by the session (single device); resolved
/// by the snippet loader only.
pub type NgxVulkanCreateFeature1Fn = unsafe extern "C" fn(
    *mut core::ffi::c_void,
    *mut core::ffi::c_void,
    i32,
    *mut core::ffi::c_void,
    *mut *mut core::ffi::c_void,
) -> NgxResult;

/// `NVSDK_NGX_VULKAN_EvaluateFeature`: `(CmdBuffer,
/// FeatureHandle, Parameters, ProgressCallback)` — the 4th
/// argument is an optional progress callback; the session
/// always passes NULL. (An earlier version of this module
/// declared the 4th argument as a `FeatureEvalInfo` — the
/// SDK 310 header has no such parameter for this function.)
pub type NgxVulkanEvaluateFeatureFn = unsafe extern "C" fn(
    *mut core::ffi::c_void,
    *const core::ffi::c_void,
    *const core::ffi::c_void,
    *const core::ffi::c_void,
) -> NgxResult;

/// `NVSDK_NGX_VULKAN_ReleaseFeature(InHandle)`.
pub type NgxVulkanReleaseFeatureFn =
    unsafe extern "C" fn(*mut core::ffi::c_void) -> NgxResult;

/// `NVSDK_NGX_VULKAN_Shutdown1(InDevice)` — NULL shuts down
/// all devices. The current shutdown entry point;
/// parameterless `Shutdown()` is deprecated.
pub type NgxVulkanShutdown1Fn =
    unsafe extern "C" fn(*mut core::ffi::c_void) -> NgxResult;

/// `NVSDK_NGX_VULKAN_Shutdown()` (deprecated) — fallback
/// when `Shutdown1` is absent.
pub type NgxVulkanShutdownFn = unsafe extern "C" fn() -> NgxResult;

/// `NVSDK_NGX_VULKAN_AllocateParameters(OutParameters)`.
pub type NgxVulkanAllocateParametersFn =
    unsafe extern "C" fn(*mut *mut core::ffi::c_void) -> NgxResult;

/// `NVSDK_NGX_VULKAN_DestroyParameters(InParameters)`.
pub type NgxVulkanDestroyParametersFn =
    unsafe extern "C" fn(*mut core::ffi::c_void) -> NgxResult;

/// `NVSDK_NGX_VULKAN_GetCapabilityParameters(OutParameters)`
/// — like `AllocateParameters` but pre-populated with NGX /
/// feature capabilities.
pub type NgxVulkanGetCapabilityParametersFn =
    unsafe extern "C" fn(*mut *mut core::ffi::c_void) -> NgxResult;

/// `NVSDK_NGX_VULKAN_GetParameters(OutParameters)`
/// (deprecated) — fallback when `AllocateParameters` returns
/// `FAIL_OutOfDate` on an old driver.
pub type NgxVulkanGetParametersFn =
    unsafe extern "C" fn(*mut *mut core::ffi::c_void) -> NgxResult;

/// `NVSDK_NGX_VULKAN_GetScratchBufferSize(FeatureID,
/// Parameters, OutSizeInBytes)`.
pub type NgxVulkanGetScratchBufferSizeFn = unsafe extern "C" fn(
    i32,
    *const core::ffi::c_void,
    *mut usize,
) -> NgxResult;

/// `NVSDK_NGX_GetAPIVersion(OutApiVersionMajor,
/// OutApiVersionMinor)`.
pub type NgxGetApiVersionFn =
    unsafe extern "C" fn(*mut u32, *mut u32) -> NgxResult;

/// `NVSDK_NGX_Parameter_SetULL(Parameter, Name, Value)`.
pub type NgxParameterSetUllFn = unsafe extern "C" fn(
    *mut core::ffi::c_void,
    *const core::ffi::c_char,
    u64,
);
/// `NVSDK_NGX_Parameter_SetUI(Parameter, Name, Value)` —
/// one of the free parameter helpers (`nvsdk_ngx_params.h`).
/// They call through the parameter object's C++ vtable; when
/// the core does not export them, [`NgxParams`] falls back
/// to calling the vtable slots directly.
pub type NgxParameterSetUiFn = unsafe extern "C" fn(
    *mut core::ffi::c_void,
    *const core::ffi::c_char,
    u32,
);
/// `NVSDK_NGX_Parameter_SetF(Parameter, Name, Value)`.
pub type NgxParameterSetFFn = unsafe extern "C" fn(
    *mut core::ffi::c_void,
    *const core::ffi::c_char,
    f32,
);
/// `NVSDK_NGX_Parameter_SetI(Parameter, Name, Value)`.
pub type NgxParameterSetIFn = unsafe extern "C" fn(
    *mut core::ffi::c_void,
    *const core::ffi::c_char,
    i32,
);
/// `NVSDK_NGX_Parameter_SetVoidPointer(Parameter, Name, Value)`.
pub type NgxParameterSetVoidPointerFn = unsafe extern "C" fn(
    *mut core::ffi::c_void,
    *const core::ffi::c_char,
    *mut core::ffi::c_void,
);
/// `NVSDK_NGX_Parameter_GetUI(Parameter, Name, OutValue)`.
pub type NgxParameterGetUiFn = unsafe extern "C" fn(
    *mut core::ffi::c_void,
    *const core::ffi::c_char,
    *mut u32,
) -> NgxResult;

/// DLSS-G parameter names (`nvsdk_ngx_defs_dlssg.h`).
pub const PARAM_DLSSG_BACKBUFFER: &str = "DLSSG.Backbuffer";
pub const PARAM_DLSSG_MVECS: &str = "DLSSG.MVecs";
pub const PARAM_DLSSG_DEPTH: &str = "DLSSG.Depth";
pub const PARAM_DLSSG_HUDLESS: &str = "DLSSG.HUDLess";
pub const PARAM_DLSSG_OUTPUT_INTERPOLATED: &str = "DLSSG.OutputInterpolated";
pub const PARAM_DLSSG_OUTPUT_REAL: &str = "DLSSG.OutputReal";
pub const PARAM_DLSSG_WIDTH: &str = "DLSSG.Width";
pub const PARAM_DLSSG_HEIGHT: &str = "DLSSG.Height";
pub const PARAM_DLSSG_BACKBUFFER_FORMAT: &str = "DLSSG.BackbufferFormat";
pub const PARAM_DLSSG_JITTER_X: &str = "DLSSG.JitterOffsetX";
pub const PARAM_DLSSG_JITTER_Y: &str = "DLSSG.JitterOffsetY";
pub const PARAM_DLSSG_MVEC_SCALE_X: &str = "DLSSG.MvecScaleX";
pub const PARAM_DLSSG_MVEC_SCALE_Y: &str = "DLSSG.MvecScaleY";
pub const PARAM_DLSSG_RESET: &str = "DLSSG.Reset";
pub const PARAM_DLSSG_BACKBUFFER_FRAME_ID: &str = "DLSSG.BackbufferFrameID";
pub const PARAM_DLSSG_MULTI_FRAME_COUNT: &str = "DLSSG.MultiFrameCount";
pub const PARAM_DLSSG_MULTI_FRAME_INDEX: &str = "DLSSG.MultiFrameIndex";
pub const PARAM_DLSSG_CAMERA_VIEW_TO_CLIP: &str = "DLSSG.CameraViewToClip";
pub const PARAM_DLSSG_CLIP_TO_CAMERA_VIEW: &str = "DLSSG.ClipToCameraView";
pub const PARAM_DLSSG_CLIP_TO_PREV_CLIP: &str = "DLSSG.ClipToPrevClip";
pub const PARAM_DLSSG_PREV_CLIP_TO_CLIP: &str = "DLSSG.PrevClipToClip";
pub const PARAM_DLSSG_CAMERA_NEAR: &str = "DLSSG.CameraNear";
pub const PARAM_DLSSG_CAMERA_FAR: &str = "DLSSG.CameraFar";
pub const PARAM_DLSSG_CAMERA_FOV: &str = "DLSSG.CameraFOV";
pub const PARAM_DLSSG_CAMERA_ASPECT: &str = "DLSSG.CameraAspectRatio";
pub const PARAM_DLSSG_COLOR_BUFFERS_HDR: &str = "DLSSG.ColorBuffersHDR";
pub const PARAM_DLSSG_DEPTH_INVERTED: &str = "DLSSG.DepthInverted";
pub const PARAM_DLSSG_CAMERA_MOTION_INCLUDED: &str = "DLSSG.CameraMotionIncluded";
pub const PARAM_DLSSG_ORTHO_PROJECTION: &str = "DLSSG.OrthoProjection";
pub const PARAM_DLSSG_NOT_RENDERING_GAME_FRAMES: &str = "DLSSG.NotRenderingGameFrames";
pub const PARAM_DLSSG_RESOURCE_ALWAYS_PROVIDED: &str = "DLSSG.ResourceAlwaysProvidedFlags";
pub const PARAM_DLSSG_RESOURCE_NEVER_PROVIDED: &str = "DLSSG.ResourceNeverProvidedFlags";
/// Generic width/height parameter names (`nvsdk_ngx_defs.h`).
pub const PARAM_WIDTH: &str = "Width";
pub const PARAM_HEIGHT: &str = "Height";
/// Feature-availability capability names (`nvsdk_ngx_defs_dlssg.h`).
pub const PARAM_FRAME_GENERATION_AVAILABLE: &str = "FrameGeneration.Available";
pub const PARAM_FRAME_GENERATION_FEATURE_INIT_RESULT: &str =
    "FrameGeneration.FeatureInitResult";

/// DLSS-G resource-flag bits (`NVSDK_NGX_DLSSG_ResourceFlags`).
pub const DLSSG_FLAG_BACKBUFFER: u32 = 1 << 0;
pub const DLSSG_FLAG_MVECS: u32 = 1 << 1;
pub const DLSSG_FLAG_DEPTH: u32 = 1 << 2;
pub const DLSSG_FLAG_HUDLESS: u32 = 1 << 3;
pub const DLSSG_FLAG_OUTPUT_INTERPOLATED: u32 = 1 << 24;
pub const DLSSG_FLAG_OUTPUT_REAL: u32 = 1 << 25;

/// Honest DLSS availability on this machine/build.
///
/// `LibraryLoaded` is the furthest this VM can get: the
/// runtime is present and its entry points resolve. It does
/// **not** mean frame generation works — see the module docs.
/// Only `Ready` (NGX initialised + DLSS-G feature created on
/// RTX hardware) means frames are actually generated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DlssStatus {
    /// Not Windows/Linux x86_64 (Android, wasm, macOS, aarch64…).
    /// No NGX runtime exists for this platform in the tree.
    UnsupportedPlatform,
    /// The adapter is not NVIDIA. The licence (supplement §1)
    /// permits DLSS only on systems with NVIDIA GPUs, and NGX
    /// needs an RTX GPU + NVIDIA driver anyway.
    NoNvidiaGpu,
    /// No NGX DLSS-G runtime was found in the vendored location
    /// or on the system library path.
    LibraryNotFound,
    /// A candidate runtime file exists but could not be loaded,
    /// or a required NGX entry point is missing from it.
    LibraryLoadFailed,
    /// The NGX DLSS-G runtime loaded and every required Vulkan
    /// entry point resolved. NGX has NOT been initialised and no
    /// frame has been generated — see the module docs.
    LibraryLoaded,
    /// NGX initialised and a DLSS-G feature created on RTX
    /// hardware. Unreachable in this build.
    Ready,
}

impl DlssStatus {
    /// True only when DLSS frame generation is actually running
    /// (NGX initialised + DLSS-G feature created). False for
    /// every other status, including `LibraryLoaded`.
    pub fn can_generate_frames(&self) -> bool {
        matches!(self, DlssStatus::Ready)
    }

    /// True when the NGX runtime is present and its entry points
    /// resolved (`LibraryLoaded` or `Ready`).
    pub fn runtime_present(&self) -> bool {
        matches!(self, DlssStatus::LibraryLoaded | DlssStatus::Ready)
    }

    /// One-line, honest human-readable reason for this status,
    /// suitable for the editor dropdown / status bar.
    pub fn describe(&self) -> &'static str {
        match self {
            DlssStatus::UnsupportedPlatform => {
                "DLSS is not available on this platform (needs Windows or Linux x86_64)."
            }
            DlssStatus::NoNvidiaGpu => {
                "DLSS needs an NVIDIA RTX GPU; this adapter is not NVIDIA."
            }
            DlssStatus::LibraryNotFound => {
                "DLSS runtime not found — no NGX DLSS-G library downloaded, vendored, or installed. Use the \"DLSS runtime\" row in the frame-generation settings to download it from NVIDIA's official DLSS release (SDK 310.9.16, SHA-256 verified); frame generation is off until then."
            }
            DlssStatus::LibraryLoadFailed => {
                "DLSS runtime found but could not be loaded, or an NGX entry point is missing."
            }
            DlssStatus::LibraryLoaded => {
                "DLSS runtime loaded. Frame generation is not active yet — it activates when DLSS is selected (NGX initialisation + feature creation run then)."
            }
            DlssStatus::Ready => "DLSS frame generation is active.",
        }
    }
}

/// Why a runtime load failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DlssLoadError {
    /// No candidate path existed / could be opened.
    NotFound,
    /// The file exists but `dlopen`/`LoadLibrary` failed.
    LoadFailed(String),
    /// The library loaded but a required NGX symbol is missing.
    MissingSymbol(&'static str),
}

impl std::fmt::Display for DlssLoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DlssLoadError::NotFound => write!(f, "no NGX library found"),
            DlssLoadError::LoadFailed(e) => write!(f, "could not load NGX library: {e}"),
            DlssLoadError::MissingSymbol(s) => {
                write!(f, "NGX library is missing required symbol {s}")
            }
        }
    }
}

/// The dynamically loaded NGX DLSS-G **snippet** (feature
/// library) — the vendored runtime.
///
/// Holds the `Library` (dropping it unloads the runtime) plus
/// the resolved Vulkan entry points. This is the **probe**
/// only: it proves the vendored feature runtime is intact.
/// The session never calls these entry points — see the module
/// docs (the snippet's plain `Init` is a stub; the parameter
/// functions do not exist here at all). The one exception is
/// documentation: the corrected signatures below are the
/// snippet ABI, verified against the SDK 310.9.16 headers and
/// the binary's disassembly.
///
/// Wasm has no dynamic loading (`libloading::Library` does not exist
/// for wasm32 targets), so the whole loader is compiled out there and
/// `probe_dlss` reports `UnsupportedPlatform` — this gate is what
/// keeps the HTML/WASM export building (found 2026-12-05: the wasm
/// build failed with E0425/E0433 on this type before the gate).
#[cfg(not(target_family = "wasm"))]
#[derive(Debug)]
pub struct DlssLoader {
    _lib: libloading::Library,
    /// `NVSDK_NGX_VULKAN_Init` (snippet, 6 args) — a STUB in
    /// the vendored binary: it unconditionally returns
    /// `FAIL_FeatureNotSupported`. Resolved so the probe can
    /// prove the symbol exists; never called.
    pub vulkan_init: NgxVulkanSnippetInitFn,
    /// `NVSDK_NGX_VULKAN_Init_Ext` (snippet, 7 args) — real,
    /// core-facing. Never called by the app.
    pub vulkan_init_ext: NgxVulkanInitExtFn,
    /// `NVSDK_NGX_VULKAN_Init_Ext2` (snippet, 9 args) — real,
    /// core-facing. Never called by the app.
    pub vulkan_init_ext2: NgxVulkanInitExt2Fn,
    /// `NVSDK_NGX_VULKAN_CreateFeature`
    pub vulkan_create_feature: NgxVulkanCreateFeatureFn,
    /// `NVSDK_NGX_VULKAN_CreateFeature1`
    pub vulkan_create_feature1: NgxVulkanCreateFeature1Fn,
    /// `NVSDK_NGX_VULKAN_EvaluateFeature`
    pub vulkan_evaluate_feature: NgxVulkanEvaluateFeatureFn,
    /// `NVSDK_NGX_VULKAN_GetFeatureRequirements`
    pub vulkan_get_feature_requirements: NgxVulkanGetFeatureRequirementsFn,
    /// `NVSDK_NGX_VULKAN_ReleaseFeature`
    pub vulkan_release_feature: NgxVulkanReleaseFeatureFn,
    /// `NVSDK_NGX_VULKAN_Shutdown`
    pub vulkan_shutdown: NgxVulkanShutdownFn,
    /// `NVSDK_NGX_VULKAN_Shutdown1`
    pub vulkan_shutdown1: NgxVulkanShutdown1Fn,
    /// `NVSDK_NGX_VULKAN_GetScratchBufferSize`
    pub vulkan_get_scratch_buffer_size: NgxVulkanGetScratchBufferSizeFn,
    /// `NVSDK_NGX_GetAPIVersion`
    pub get_api_version: NgxGetApiVersionFn,
}

/// Every NGX symbol the snippet loader requires, in load order.
#[cfg(not(target_family = "wasm"))]
const REQUIRED_SNIPPET_SYMBOLS: &[&str] = &[
    "NVSDK_NGX_VULKAN_Init",
    "NVSDK_NGX_VULKAN_Init_Ext",
    "NVSDK_NGX_VULKAN_Init_Ext2",
    "NVSDK_NGX_VULKAN_CreateFeature",
    "NVSDK_NGX_VULKAN_CreateFeature1",
    "NVSDK_NGX_VULKAN_EvaluateFeature",
    "NVSDK_NGX_VULKAN_GetFeatureRequirements",
    "NVSDK_NGX_VULKAN_ReleaseFeature",
    "NVSDK_NGX_VULKAN_Shutdown",
    "NVSDK_NGX_VULKAN_Shutdown1",
    "NVSDK_NGX_VULKAN_GetScratchBufferSize",
    "NVSDK_NGX_GetAPIVersion",
];

#[cfg(not(target_family = "wasm"))]
impl DlssLoader {
    /// Load the NGX DLSS-G snippet from one explicit path and
    /// resolve every required entry point. No search, no
    /// fallback — the caller picks the file (tests use this;
    /// production uses [`DlssLoader::load_default`]).
    ///
    /// # Safety
    /// `libloading` loads and executes the library's initialisers;
    /// only load runtimes from trusted locations (the vendored
    /// tree or the system library path).
    pub unsafe fn load_from_path(path: &Path) -> Result<Self, DlssLoadError> {
        // `libloading::Library::new` errors when the file does not
        // exist; distinguish that (NotFound) from a real load
        // failure so the probe can report honestly.
        if !path.exists() {
            return Err(DlssLoadError::NotFound);
        }
        let lib = libloading::Library::new(path).map_err(|e| {
            DlssLoadError::LoadFailed(e.to_string())
        })?;
        Self::from_library(lib)
    }

    /// Load the snippet from the default candidate list: the
    /// downloaded runtime first, then the vendored copy next
    /// to the executable / in the source tree, then the bare
    /// soname/DLL name on the system search path. A candidate
    /// that fails to load (other than NotFound) is recorded
    /// and the next candidate is tried — a corrupt first
    /// candidate never blocks a good later one. Returns
    /// `NotFound` when no candidate exists anywhere.
    ///
    /// # Safety
    /// See [`DlssLoader::load_from_path`].
    pub unsafe fn load_default() -> Result<Self, DlssLoadError> {
        let mut last_err = DlssLoadError::NotFound;
        for candidate in default_candidates() {
            match Self::load_from_path(&candidate) {
                Ok(loader) => return Ok(loader),
                Err(DlssLoadError::NotFound) => continue,
                Err(e) => last_err = e,
            }
        }
        Err(last_err)
    }

    fn from_library(lib: libloading::Library) -> Result<Self, DlssLoadError> {
        // Resolve every required symbol; a runtime missing one is
        // not a usable NGX runtime, not a partial success.
        // (libloading symbol names must be NUL-terminated.)
        unsafe {
            macro_rules! sym {
                ($name:literal, $ty:ty) => {
                    *lib.get::<$ty>(concat!($name, "\0").as_bytes()).map_err(|_| {
                        DlssLoadError::MissingSymbol($name)
                    })?
                };
            }
            let loader = Self {
                vulkan_init: sym!("NVSDK_NGX_VULKAN_Init", NgxVulkanSnippetInitFn),
                vulkan_init_ext: sym!("NVSDK_NGX_VULKAN_Init_Ext", NgxVulkanInitExtFn),
                vulkan_init_ext2: sym!("NVSDK_NGX_VULKAN_Init_Ext2", NgxVulkanInitExt2Fn),
                vulkan_create_feature: sym!(
                    "NVSDK_NGX_VULKAN_CreateFeature",
                    NgxVulkanCreateFeatureFn
                ),
                vulkan_create_feature1: sym!(
                    "NVSDK_NGX_VULKAN_CreateFeature1",
                    NgxVulkanCreateFeature1Fn
                ),
                vulkan_evaluate_feature: sym!(
                    "NVSDK_NGX_VULKAN_EvaluateFeature",
                    NgxVulkanEvaluateFeatureFn
                ),
                vulkan_get_feature_requirements: sym!(
                    "NVSDK_NGX_VULKAN_GetFeatureRequirements",
                    NgxVulkanGetFeatureRequirementsFn
                ),
                vulkan_release_feature: sym!(
                    "NVSDK_NGX_VULKAN_ReleaseFeature",
                    NgxVulkanReleaseFeatureFn
                ),
                vulkan_shutdown: sym!("NVSDK_NGX_VULKAN_Shutdown", NgxVulkanShutdownFn),
                vulkan_shutdown1: sym!(
                    "NVSDK_NGX_VULKAN_Shutdown1",
                    NgxVulkanShutdown1Fn
                ),
                vulkan_get_scratch_buffer_size: sym!(
                    "NVSDK_NGX_VULKAN_GetScratchBufferSize",
                    NgxVulkanGetScratchBufferSizeFn
                ),
                get_api_version: sym!("NVSDK_NGX_GetAPIVersion", NgxGetApiVersionFn),
                _lib: lib,
            };
            // `REQUIRED_SNIPPET_SYMBOLS` is the single source of
            // truth for the set above; fail loudly in tests if
            // they drift.
            debug_assert_eq!(REQUIRED_SNIPPET_SYMBOLS.len(), 12);
            Ok(loader)
        }
    }
}

/// Candidate snippet locations, in order.
///
/// First the runtime downloaded at runtime into the app's
/// per-user data directory (see
/// [`crate::dlss_download::downloaded_runtime_path`]) — the
/// supported path. Then the locally re-vendored
/// `libnvidia-ngx-dlssg.so.310.9.16` / `nvngx_dlssg.dll` found
/// by walking up from the current executable (covers
/// `target/debug|release/spark` and packaged layouts) and from
/// the current directory (covers `cargo test` from the
/// workspace root) — for developers who re-vendor locally;
/// the repo itself does not ship them, so a fresh clone finds
/// nothing here. Then the bare soname / unversioned name on
/// the system library path. Other platforms: no candidates —
/// there is no NGX runtime.
pub fn default_candidates() -> Vec<PathBuf> {
    default_candidates_with_downloaded(crate::dlss_download::downloaded_runtime_path())
}

/// The ordered loader candidates, with the downloaded
/// runtime location given explicitly (the testable core —
/// [`default_candidates`] resolves the real location and
/// calls this). Pass `None` when no runtime is downloaded.
pub fn default_candidates_with_downloaded(downloaded: Option<PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    // Downloaded runtime first: it is the supported path,
    // and a user who re-downloaded a fresh copy must get it,
    // not a stale vendored one.
    if let Some(path) = downloaded {
        out.push(path);
    }
    #[cfg(target_os = "linux")]
    let (rel_dir, file): (&str, &str) = (
        "vendor/dlss/lib/Linux_x86_64/rel",
        "libnvidia-ngx-dlssg.so.310.9.16",
    );
    #[cfg(target_os = "windows")]
    let (rel_dir, file): (&str, &str) =
        ("vendor/dlss/lib/Windows_x86_64/rel", "nvngx_dlssg.dll");
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    let (rel_dir, file): (&str, &str) = ("", "");
    if !rel_dir.is_empty() {
        // Walk up from the executable: exe dir, then each parent
        // (covers target/<profile>/, target/<profile>/deps/,
        // and packaged bin/ layouts).
        if let Ok(exe) = std::env::current_exe() {
            let mut dir = exe.parent().map(Path::to_path_buf);
            for _ in 0..4 {
                let Some(d) = dir else { break };
                out.push(d.join(rel_dir).join(file));
                dir = d.parent().map(Path::to_path_buf);
            }
        }
        // And from the working directory (cargo test / dev runs).
        if let Ok(cwd) = std::env::current_dir() {
            out.push(cwd.join(rel_dir).join(file));
        }
    }
    // Bare name last: the system library path (a driver- or
    // user-installed NGX runtime, if any).
    #[cfg(target_os = "linux")]
    {
        out.push(PathBuf::from("libnvidia-ngx-dlssg.so.310.9.16"));
        out.push(PathBuf::from("libnvidia-ngx-dlssg.so"));
    }
    #[cfg(target_os = "windows")]
    {
        out.push(PathBuf::from("nvngx_dlssg.dll"));
    }
    out
}

/// The directory holding the NGX DLSS-G feature runtime (the
/// `rel/` dir when vendored, the per-user download dir when
/// fetched at runtime), if one can be found — this is the
/// search path handed to the NGX core through
/// [`NgxFeatureCommonInfo`] so it can load the feature DLL.
/// The downloaded location comes first (see
/// [`default_candidates`]). `None` when no runtime exists
/// anywhere (the core then falls back to its own search:
/// application folder + driver paths).
pub fn vendored_feature_dir() -> Option<PathBuf> {
    default_candidates()
        .into_iter()
        .find(|p| p.exists())
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

/// Probe DLSS availability for this adapter: platform, then GPU
/// vendor (licence supplement §1 — NVIDIA GPUs only), then the
/// snippet load. Never panics; never claims frame generation
/// works. On this VM (no NVIDIA GPU) this returns
/// [`DlssStatus::NoNvidiaGpu`]; on an NVIDIA machine without the
/// runtime it returns `LibraryNotFound`; with the runtime present
/// it returns `LibraryLoaded` — still not `Ready`.
pub fn probe_dlss(vendor: GpuVendor) -> DlssStatus {
    if !cfg!(any(target_os = "linux", target_os = "windows"))
        || !cfg!(target_arch = "x86_64")
    {
        return DlssStatus::UnsupportedPlatform;
    }
    if vendor != GpuVendor::Nvidia {
        return DlssStatus::NoNvidiaGpu;
    }
    // SAFETY: the candidates are the vendored tree / system
    // library path — trusted locations. The loader is dropped at
    // the end of this call (probe only; nothing is retained).
    // Wasm has no loader (see the struct gate above), so this
    // branch is compiled out there; the early return above already
    // reports UnsupportedPlatform on wasm.
    #[cfg(not(target_family = "wasm"))]
    {
        let loaded = unsafe { DlssLoader::load_default() };
        return match loaded {
            Ok(_loader) => DlssStatus::LibraryLoaded,
            Err(DlssLoadError::NotFound) => DlssStatus::LibraryNotFound,
            Err(_) => DlssStatus::LibraryLoadFailed,
        };
    }
    #[cfg(target_family = "wasm")]
    {
        DlssStatus::UnsupportedPlatform
    }
}

/// The vendored runtime path relative to the crate manifest, for
/// tests. `None` on platforms without a vendored runtime.
#[cfg(test)]
pub(crate) fn vendored_runtime_path() -> Option<PathBuf> {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
            "../../vendor/dlss/lib/Linux_x86_64/rel/libnvidia-ngx-dlssg.so.310.9.16",
        ))
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
            "../../vendor/dlss/lib/Windows_x86_64/rel/nvngx_dlssg.dll",
        ))
    }
    #[cfg(not(all(
        any(target_os = "linux", target_os = "windows"),
        target_arch = "x86_64"
    )))]
    {
        None
    }
}

// ---------------------------------------------------------------------
// The NGX core loader (app-facing API).
//
// Loads the driver NGX core — `libnvidia-ngx.so.1` /
// `libnvidia-ngx.so` on Linux, `nvngx.dll` on Windows — and
// resolves the entry points the session calls. Nothing here
// touches the vendored snippet: the core loads the feature
// DLL itself, told where to look by `NgxFeatureCommonInfo`.
// ---------------------------------------------------------------------

/// Every core symbol the session requires, in load order.
#[cfg(not(target_family = "wasm"))]
const REQUIRED_CORE_SYMBOLS: &[&str] = &[
    "NVSDK_NGX_VULKAN_Init_with_ProjectID",
    "NVSDK_NGX_VULKAN_AllocateParameters",
    "NVSDK_NGX_VULKAN_DestroyParameters",
    "NVSDK_NGX_VULKAN_GetFeatureRequirements",
    "NVSDK_NGX_VULKAN_CreateFeature",
    "NVSDK_NGX_VULKAN_EvaluateFeature",
    "NVSDK_NGX_VULKAN_ReleaseFeature",
    "NVSDK_NGX_VULKAN_Shutdown1",
];

/// The dynamically loaded NGX core library (driver).
///
/// Required symbols are resolved in the constructor; a core
/// missing one is not usable, not a partial success.
/// Optional symbols (`get_capability_parameters`,
/// `get_parameters`, `shutdown`, `get_scratch_buffer_size`,
/// the `Parameter_Set*/Get*` helpers) are `None` when absent
/// and the session falls back (see [`NgxParams`] and
/// [`DlssSession::activate`]).
#[cfg(not(target_family = "wasm"))]
#[derive(Debug)]
pub struct DlssCoreLoader {
    _lib: libloading::Library,
    /// `NVSDK_NGX_VULKAN_Init_with_ProjectID`
    pub init_with_project_id: NgxVulkanInitWithProjectIdFn,
    /// `NVSDK_NGX_VULKAN_Init` (9 args) — resolved for
    /// completeness; never called (no NVIDIA-issued numeric
    /// application id exists for this engine).
    pub init: Option<NgxVulkanInitFn>,
    /// `NVSDK_NGX_VULKAN_AllocateParameters`
    pub allocate_parameters: NgxVulkanAllocateParametersFn,
    /// `NVSDK_NGX_VULKAN_DestroyParameters`
    pub destroy_parameters: NgxVulkanDestroyParametersFn,
    /// `NVSDK_NGX_VULKAN_GetCapabilityParameters` (optional)
    pub get_capability_parameters: Option<NgxVulkanGetCapabilityParametersFn>,
    /// `NVSDK_NGX_VULKAN_GetParameters` (deprecated, optional)
    pub get_parameters: Option<NgxVulkanGetParametersFn>,
    /// `NVSDK_NGX_VULKAN_GetFeatureRequirements`
    pub get_feature_requirements: NgxVulkanGetFeatureRequirementsFn,
    /// `NVSDK_NGX_VULKAN_CreateFeature`
    pub create_feature: NgxVulkanCreateFeatureFn,
    /// `NVSDK_NGX_VULKAN_EvaluateFeature`
    pub evaluate_feature: NgxVulkanEvaluateFeatureFn,
    /// `NVSDK_NGX_VULKAN_ReleaseFeature`
    pub release_feature: NgxVulkanReleaseFeatureFn,
    /// `NVSDK_NGX_VULKAN_Shutdown1`
    pub shutdown1: NgxVulkanShutdown1Fn,
    /// `NVSDK_NGX_VULKAN_Shutdown` (deprecated, optional)
    pub shutdown: Option<NgxVulkanShutdownFn>,
    /// `NVSDK_NGX_VULKAN_GetScratchBufferSize` (optional)
    pub get_scratch_buffer_size: Option<NgxVulkanGetScratchBufferSizeFn>,
    /// `NVSDK_NGX_Parameter_SetULL` (optional — vtable fallback)
    pub parameter_set_ull: Option<NgxParameterSetUllFn>,
    /// `NVSDK_NGX_Parameter_SetUI` (optional — vtable fallback)
    pub parameter_set_ui: Option<NgxParameterSetUiFn>,
    /// `NVSDK_NGX_Parameter_SetF` (optional — vtable fallback)
    pub parameter_set_f: Option<NgxParameterSetFFn>,
    /// `NVSDK_NGX_Parameter_SetI` (optional — vtable fallback)
    pub parameter_set_i: Option<NgxParameterSetIFn>,
    /// `NVSDK_NGX_Parameter_SetVoidPointer` (optional)
    pub parameter_set_void_pointer: Option<NgxParameterSetVoidPointerFn>,
    /// `NVSDK_NGX_Parameter_GetUI` (optional — vtable fallback)
    pub parameter_get_ui: Option<NgxParameterGetUiFn>,
}

/// Candidate NGX core libraries, in order. The driver
/// installs the versioned soname on the system library path;
/// the bare name is the fallback; the absolute multiarch path
/// covers systems whose loader cache does not list it.
pub fn core_candidates() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    #[cfg(target_os = "linux")]
    {
        out.push(PathBuf::from("libnvidia-ngx.so.1"));
        out.push(PathBuf::from("libnvidia-ngx.so"));
        out.push(PathBuf::from(
            "/usr/lib/x86_64-linux-gnu/libnvidia-ngx.so.1",
        ));
        out.push(PathBuf::from("/usr/lib64/libnvidia-ngx.so.1"));
    }
    #[cfg(target_os = "windows")]
    {
        out.push(PathBuf::from("nvngx.dll"));
    }
    out
}

#[cfg(not(target_family = "wasm"))]
impl DlssCoreLoader {
    /// Load the NGX core from one explicit path and resolve
    /// the required app-facing entry points.
    ///
    /// # Safety
    /// Only load the driver NGX core / a trusted NGX library.
    pub unsafe fn load_from_path(path: &Path) -> Result<Self, DlssLoadError> {
        // A bare soname has no path to `exists()`-check; treat
        // a load failure of a bare name as NotFound so the
        // candidate loop keeps trying.
        let is_bare = path.parent().is_some_and(|p| p.as_os_str().is_empty());
        if !is_bare && !path.exists() {
            return Err(DlssLoadError::NotFound);
        }
        let lib = libloading::Library::new(path).map_err(|e| {
            if is_bare {
                DlssLoadError::NotFound
            } else {
                DlssLoadError::LoadFailed(e.to_string())
            }
        })?;
        Self::from_library(lib)
    }

    /// Load the core from the default candidate list.
    /// Returns `NotFound` when no driver NGX core exists
    /// anywhere — the normal case on a machine without an
    /// NVIDIA driver (including this VM).
    ///
    /// # Safety
    /// See [`DlssCoreLoader::load_from_path`].
    pub unsafe fn load_default() -> Result<Self, DlssLoadError> {
        let mut last_err = DlssLoadError::NotFound;
        for candidate in core_candidates() {
            match Self::load_from_path(&candidate) {
                Ok(loader) => return Ok(loader),
                Err(DlssLoadError::NotFound) => continue,
                Err(e) => last_err = e,
            }
        }
        Err(last_err)
    }

    fn from_library(lib: libloading::Library) -> Result<Self, DlssLoadError> {
        unsafe {
            macro_rules! sym {
                ($name:literal, $ty:ty) => {
                    *lib.get::<$ty>(concat!($name, "\0").as_bytes()).map_err(|_| {
                        DlssLoadError::MissingSymbol($name)
                    })?
                };
            }
            macro_rules! opt_sym {
                ($name:literal, $ty:ty) => {
                    lib.get::<$ty>(concat!($name, "\0").as_bytes())
                        .ok()
                        .map(|s| *s)
                };
            }
            let loader = Self {
                init_with_project_id: sym!(
                    "NVSDK_NGX_VULKAN_Init_with_ProjectID",
                    NgxVulkanInitWithProjectIdFn
                ),
                init: opt_sym!("NVSDK_NGX_VULKAN_Init", NgxVulkanInitFn),
                allocate_parameters: sym!(
                    "NVSDK_NGX_VULKAN_AllocateParameters",
                    NgxVulkanAllocateParametersFn
                ),
                destroy_parameters: sym!(
                    "NVSDK_NGX_VULKAN_DestroyParameters",
                    NgxVulkanDestroyParametersFn
                ),
                get_capability_parameters: opt_sym!(
                    "NVSDK_NGX_VULKAN_GetCapabilityParameters",
                    NgxVulkanGetCapabilityParametersFn
                ),
                get_parameters: opt_sym!(
                    "NVSDK_NGX_VULKAN_GetParameters",
                    NgxVulkanGetParametersFn
                ),
                get_feature_requirements: sym!(
                    "NVSDK_NGX_VULKAN_GetFeatureRequirements",
                    NgxVulkanGetFeatureRequirementsFn
                ),
                create_feature: sym!(
                    "NVSDK_NGX_VULKAN_CreateFeature",
                    NgxVulkanCreateFeatureFn
                ),
                evaluate_feature: sym!(
                    "NVSDK_NGX_VULKAN_EvaluateFeature",
                    NgxVulkanEvaluateFeatureFn
                ),
                release_feature: sym!(
                    "NVSDK_NGX_VULKAN_ReleaseFeature",
                    NgxVulkanReleaseFeatureFn
                ),
                shutdown1: sym!("NVSDK_NGX_VULKAN_Shutdown1", NgxVulkanShutdown1Fn),
                shutdown: opt_sym!("NVSDK_NGX_VULKAN_Shutdown", NgxVulkanShutdownFn),
                get_scratch_buffer_size: opt_sym!(
                    "NVSDK_NGX_VULKAN_GetScratchBufferSize",
                    NgxVulkanGetScratchBufferSizeFn
                ),
                parameter_set_ull: opt_sym!(
                    "NVSDK_NGX_Parameter_SetULL",
                    NgxParameterSetUllFn
                ),
                parameter_set_ui: opt_sym!(
                    "NVSDK_NGX_Parameter_SetUI",
                    NgxParameterSetUiFn
                ),
                parameter_set_f: opt_sym!("NVSDK_NGX_Parameter_SetF", NgxParameterSetFFn),
                parameter_set_i: opt_sym!("NVSDK_NGX_Parameter_SetI", NgxParameterSetIFn),
                parameter_set_void_pointer: opt_sym!(
                    "NVSDK_NGX_Parameter_SetVoidPointer",
                    NgxParameterSetVoidPointerFn
                ),
                parameter_get_ui: opt_sym!(
                    "NVSDK_NGX_Parameter_GetUI",
                    NgxParameterGetUiFn
                ),
                _lib: lib,
            };
            debug_assert_eq!(REQUIRED_CORE_SYMBOLS.len(), 8);
            Ok(loader)
        }
    }
}

// ---------------------------------------------------------------------
// NGX parameter maps.
//
// `NVSDK_NGX_Parameter` is a C++ class (`nvsdk_ngx_params.h`)
// with pure virtual `Set`/`Get` methods; the object is created
// by the core (`AllocateParameters`) and owned by the caller
// (destroyed with `DestroyParameters`). The SDK also declares
// free `NVSDK_NGX_Parameter_Set*` helpers that call through
// the vtable. [`NgxParams`] prefers the free helpers when the
// core exports them and otherwise calls the vtable slots
// directly — the slot order is the C++ declaration order in
// `nvsdk_ngx_params.h` (Itanium ABI: two header entries, then
// the virtuals in declaration order):
//   Set(ull)=0, Set(float)=1, Set(double)=2, Set(uint)=3,
//   Set(int)=4, Set(D3D11)=5, Set(D3D12)=6, Set(void*)=7,
//   Get(ull)=8, Get(float)=9, Get(double)=10, Get(uint)=11,
//   Get(int)=12, Get(D3D11)=13, Get(D3D12)=14, Get(void*)=15,
//   Reset()=16.
// ---------------------------------------------------------------------

/// Vtable slot indices (0-based among the virtuals) for the
/// `NVSDK_NGX_Parameter` methods this module calls. The
/// Itanium vtable has two header entries before them.
#[cfg(not(target_family = "wasm"))]
const PARAM_VTABLE_SET_ULL: usize = 0;
#[cfg(not(target_family = "wasm"))]
const PARAM_VTABLE_SET_F: usize = 1;
#[cfg(not(target_family = "wasm"))]
const PARAM_VTABLE_SET_UI: usize = 3;
#[cfg(not(target_family = "wasm"))]
const PARAM_VTABLE_SET_I: usize = 4;
#[cfg(not(target_family = "wasm"))]
const PARAM_VTABLE_SET_VOID_PTR: usize = 7;
#[cfg(not(target_family = "wasm"))]
const PARAM_VTABLE_GET_UI: usize = 11;

/// A borrowed NGX parameter map plus the functions that write
/// it. `params` must be a live object from
/// `AllocateParameters`/`GetCapabilityParameters`/
/// `GetParameters`; the caller owns its lifetime. All methods
/// are no-ops returning an error when `params` is null — they
/// never call into NGX with a null object.
#[cfg(not(target_family = "wasm"))]
pub struct NgxParams<'a> {
    params: *mut core::ffi::c_void,
    core: &'a DlssCoreLoader,
}

#[cfg(not(target_family = "wasm"))]
impl<'a> NgxParams<'a> {
    pub fn new(params: *mut core::ffi::c_void, core: &'a DlssCoreLoader) -> Self {
        Self { params, core }
    }

    /// The raw parameter object (for `CreateFeature` /
    /// `EvaluateFeature` calls).
    pub fn as_ptr(&self) -> *mut core::ffi::c_void {
        self.params
    }

    /// True when the object is non-null.
    pub fn is_valid(&self) -> bool {
        !self.params.is_null()
    }

    fn vtable_slot(&self, index: usize) -> *const core::ffi::c_void {
        // SAFETY: the caller guarantees `params` points at a
        // live NGX parameter object whose first word is its
        // vtable pointer (Itanium ABI: vtable[0] is
        // offset-to-top, vtable[1] is typeinfo, virtuals follow).
        unsafe {
            let vtable = *(self.params as *const *const *const core::ffi::c_void);
            *vtable.add(2 + index)
        }
    }

    fn cstring(name: &str) -> std::ffi::CString {
        // Parameter names are static ASCII; a NUL inside one
        // would be a programming error, not user input.
        std::ffi::CString::new(name).expect("NGX parameter name contains a NUL")
    }

    /// Set an unsigned-long-long parameter (frame ids).
    pub fn set_ull(&self, name: &str, value: u64) -> Result<(), DlssError> {
        if self.params.is_null() {
            return Err(DlssError::InvalidInputs("no NGX parameter map (null)"));
        }
        let cname = Self::cstring(name);
        unsafe {
            match self.core.parameter_set_ull {
                Some(set) => set(self.params, cname.as_ptr(), value),
                None => {
                    let slot = self.vtable_slot(PARAM_VTABLE_SET_ULL);
                    let set: NgxParameterSetUllFn = std::mem::transmute(slot);
                    set(self.params, cname.as_ptr(), value);
                }
            }
        }
        Ok(())
    }

    /// Set an unsigned-int parameter.
    pub fn set_ui(&self, name: &str, value: u32) -> Result<(), DlssError> {
        if self.params.is_null() {
            return Err(DlssError::InvalidInputs("no NGX parameter map (null)"));
        }
        let cname = Self::cstring(name);
        unsafe {
            match self.core.parameter_set_ui {
                Some(set) => set(self.params, cname.as_ptr(), value),
                None => {
                    let slot = self.vtable_slot(PARAM_VTABLE_SET_UI);
                    let set: NgxParameterSetUiFn =
                        std::mem::transmute(slot);
                    set(self.params, cname.as_ptr(), value);
                }
            }
        }
        Ok(())
    }

    /// Set a float parameter.
    pub fn set_f(&self, name: &str, value: f32) -> Result<(), DlssError> {
        if self.params.is_null() {
            return Err(DlssError::InvalidInputs("no NGX parameter map (null)"));
        }
        let cname = Self::cstring(name);
        unsafe {
            match self.core.parameter_set_f {
                Some(set) => set(self.params, cname.as_ptr(), value),
                None => {
                    let slot = self.vtable_slot(PARAM_VTABLE_SET_F);
                    let set: NgxParameterSetFFn = std::mem::transmute(slot);
                    set(self.params, cname.as_ptr(), value);
                }
            }
        }
        Ok(())
    }

    /// Set an int parameter.
    pub fn set_i(&self, name: &str, value: i32) -> Result<(), DlssError> {
        if self.params.is_null() {
            return Err(DlssError::InvalidInputs("no NGX parameter map (null)"));
        }
        let cname = Self::cstring(name);
        unsafe {
            match self.core.parameter_set_i {
                Some(set) => set(self.params, cname.as_ptr(), value),
                None => {
                    let slot = self.vtable_slot(PARAM_VTABLE_SET_I);
                    let set: NgxParameterSetIFn = std::mem::transmute(slot);
                    set(self.params, cname.as_ptr(), value);
                }
            }
        }
        Ok(())
    }

    /// Set a resource / pointer parameter (textures, matrices).
    /// The pointed-to data must outlive the NGX call that reads
    /// it (the session builds the resource structs on its own
    /// stack for the duration of each call).
    pub fn set_void_ptr(
        &self,
        name: &str,
        value: *mut core::ffi::c_void,
    ) -> Result<(), DlssError> {
        if self.params.is_null() {
            return Err(DlssError::InvalidInputs("no NGX parameter map (null)"));
        }
        let cname = Self::cstring(name);
        unsafe {
            match self.core.parameter_set_void_pointer {
                Some(set) => set(self.params, cname.as_ptr(), value),
                None => {
                    let slot = self.vtable_slot(PARAM_VTABLE_SET_VOID_PTR);
                    let set: NgxParameterSetVoidPointerFn =
                        std::mem::transmute(slot);
                    set(self.params, cname.as_ptr(), value);
                }
            }
        }
        Ok(())
    }

    /// Read an unsigned-int parameter (capability queries).
    pub fn get_ui(&self, name: &'static str) -> Result<u32, DlssError> {
        if self.params.is_null() {
            return Err(DlssError::InvalidInputs("no NGX parameter map (null)"));
        }
        let cname = Self::cstring(name);
        let mut out: u32 = 0;
        unsafe {
            let result = match self.core.parameter_get_ui {
                Some(get) => get(self.params, cname.as_ptr(), &mut out),
                None => {
                    let slot = self.vtable_slot(PARAM_VTABLE_GET_UI);
                    let get: NgxParameterGetUiFn = std::mem::transmute(slot);
                    get(self.params, cname.as_ptr(), &mut out)
                }
            };
            if !ngx_succeeded(result) {
                return Err(DlssError::ParameterGetFailed {
                    name,
                    code: result,
                });
            }
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------
// Per-frame inputs (the contract with the inputs worker).
// ---------------------------------------------------------------------

/// One frame's DLSS-G inputs, as the render pipeline hands
/// them to the session. The inputs worker (parallel work)
/// produces the motion vectors, depth, and HUD-less colour
/// and adapts its outputs to this struct; the session only
/// consumes it.
///
/// Resource rules (from `nvsdk_ngx_defs_dlssg.h`):
/// * `colour` (the backbuffer, WITH HUD), `motion_vectors`,
///   `depth` and `output_interpolated` are REQUIRED every
///   frame; `hud_less` is strongly suggested (it is what lets
///   NGX keep the UI crisp — without it the UI is baked into
///   the generated frame).
/// * All images must share the frame dimensions (`width` /
///   `height`); motion vectors and depth are full-resolution.
/// * Motion vectors are in pixels (not normalised) unless
///   `mvec_scale_*` says otherwise; `mvec_scale_*` normalises
///   them into [-1, 1] (pass 1.0/1.0 when the vectors are
///   already in the range NGX expects — the inputs worker
///   documents its convention).
/// * `frame_time_seconds` is the real frame's delta. NGX
///   DLSS-G takes NO frame-time parameter — pacing is driven
///   by `backbuffer_frame_id`, which must increment by one per
///   fully rendered backbuffer frame (even while FG is off).
///   The field is validated and kept for the caller's pacing
///   logic; it is not sent to NGX, and the docs say so rather
///   than pretending otherwise.
/// * Camera matrices must NOT contain the temporal-AA jitter
///   offset; jitter is passed separately as `jitter_x` /
///   `jitter_y` (clip-space offset).
/// * The interpolated output is written by NGX, so its
///   `read_write` flag must be true; every other input is
///   read-only.
#[derive(Debug, Clone)]
pub struct DlssFrameInputs {
    /// Frame width in pixels (all images share it).
    pub width: u32,
    /// Frame height in pixels (all images share it).
    pub height: u32,
    /// Backbuffer colour WITH HUD (required).
    pub colour: NgxImageResource,
    /// Per-pixel motion vectors (required).
    pub motion_vectors: NgxImageResource,
    /// Depth (required).
    pub depth: NgxImageResource,
    /// Scene colour BEFORE any UI/HUD is drawn (strongly
    /// suggested; `None` when the pipeline cannot provide it).
    pub hud_less: Option<NgxImageResource>,
    /// Where NGX writes the interpolated frame (required,
    /// `read_write` must be true; same format as `colour`).
    pub output_interpolated: NgxImageResource,
    /// Where NGX may write the un-interpolated ("real") frame
    /// for debug overlays (optional).
    pub output_real: Option<NgxImageResource>,
    /// Clip-space jitter offset, x (no jitter = 0.0).
    pub jitter_x: f32,
    /// Clip-space jitter offset, y (no jitter = 0.0).
    pub jitter_y: f32,
    /// Real-frame delta in seconds (validated, kept for the
    /// caller — see the struct docs; not an NGX parameter).
    pub frame_time_seconds: f32,
    /// Motion-vector normalisation scale, x (1.0 = already in
    /// the range NGX expects).
    pub mvec_scale_x: f32,
    /// Motion-vector normalisation scale, y.
    pub mvec_scale_y: f32,
    /// Increments by one per fully rendered backbuffer frame.
    pub backbuffer_frame_id: u64,
    /// True when the previous frame has no connection to this
    /// one (scene cut, teleport, first frame after activation):
    /// NGX discards its history.
    pub reset: bool,
    /// Camera view-to-clip matrix, no jitter (optional but
    /// strongly suggested; row-major `[f32; 16]`).
    pub camera_view_to_clip: Option<[f32; 16]>,
    /// Clip-to-camera-view matrix (optional).
    pub clip_to_camera_view: Option<[f32; 16]>,
    /// Clip-to-previous-clip matrix (optional).
    pub clip_to_prev_clip: Option<[f32; 16]>,
    /// Previous-clip-to-clip matrix (optional).
    pub prev_clip_to_clip: Option<[f32; 16]>,
    /// Camera near plane distance (optional).
    pub camera_near: Option<f32>,
    /// Camera far plane distance (optional).
    pub camera_far: Option<f32>,
    /// Camera field of view in radians (optional).
    pub camera_fov: Option<f32>,
    /// Camera aspect ratio, width / height (optional).
    pub camera_aspect_ratio: Option<f32>,
    /// True when the colour buffers are full HDR.
    pub color_buffers_hdr: bool,
    /// True when depth values are inverted (near = higher).
    pub depth_inverted: bool,
    /// True when camera motion is included in the motion
    /// vectors (the normal case for game motion vectors).
    pub camera_motion_included: bool,
    /// True when an orthographic projection is used.
    pub ortho_projection: bool,
}

impl DlssFrameInputs {
    /// Validate the inputs WITHOUT touching NGX: every
    /// required image present and well-formed, dimensions
    /// consistent, scalars finite and in range, matrices
    /// finite when present. Returns the first problem as a
    /// plain message — the session turns it into
    /// [`DlssError::InvalidInputs`] and never calls NGX with
    /// bad inputs. Pure: fully testable without a GPU.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.width == 0 || self.height == 0 {
            return Err("frame dimensions must be non-zero");
        }
        let check_image = |name: &str, image: &NgxImageResource| -> Result<(), &'static str> {
            if !image.is_valid() {
                return Err(match name {
                    "colour" => "colour image is missing, has a null handle, an undefined format, or zero dimensions",
                    "motion_vectors" => "motion-vector image is missing, has a null handle, an undefined format, or zero dimensions",
                    "depth" => "depth image is missing, has a null handle, an undefined format, or zero dimensions",
                    "output_interpolated" => "interpolated-output image is missing, has a null handle, an undefined format, or zero dimensions",
                    _ => "image is invalid",
                });
            }
            if image.width != self.width || image.height != self.height {
                return Err(match name {
                    "colour" => "colour image dimensions do not match the frame dimensions",
                    "motion_vectors" => "motion-vector image dimensions do not match the frame dimensions",
                    "depth" => "depth image dimensions do not match the frame dimensions",
                    "output_interpolated" => "interpolated-output image dimensions do not match the frame dimensions",
                    _ => "image dimensions do not match the frame dimensions",
                });
            }
            Ok(())
        };
        check_image("colour", &self.colour)?;
        check_image("motion_vectors", &self.motion_vectors)?;
        check_image("depth", &self.depth)?;
        check_image("output_interpolated", &self.output_interpolated)?;
        if !self.output_interpolated.read_write {
            return Err("interpolated-output image must be writable (read_write must be true)");
        }
        if self.output_interpolated.format != self.colour.format {
            return Err("interpolated-output format must match the colour format");
        }
        for (name, image) in [
            ("hud_less", self.hud_less.as_ref()),
            ("output_real", self.output_real.as_ref()),
        ] {
            if let Some(image) = image {
                if !image.is_valid() {
                    return Err(match name {
                        "hud_less" => "HUD-less image is present but invalid (null handle, undefined format, or zero dimensions)",
                        _ => "real-output image is present but invalid (null handle, undefined format, or zero dimensions)",
                    });
                }
                if image.width != self.width || image.height != self.height {
                    return Err(match name {
                        "hud_less" => "HUD-less image dimensions do not match the frame dimensions",
                        _ => "real-output image dimensions do not match the frame dimensions",
                    });
                }
            }
        }
        if let Some(image) = &self.output_real {
            if image.format != self.colour.format {
                return Err("real-output format must match the colour format");
            }
        }
        if !self.jitter_x.is_finite() || !self.jitter_y.is_finite() {
            return Err("jitter offset must be finite");
        }
        if !self.frame_time_seconds.is_finite()
            || self.frame_time_seconds <= 0.0
            || self.frame_time_seconds >= 10.0
        {
            return Err("frame time must be finite and between 0 and 10 seconds");
        }
        if !self.mvec_scale_x.is_finite()
            || !self.mvec_scale_y.is_finite()
            || self.mvec_scale_x == 0.0
            || self.mvec_scale_y == 0.0
        {
            return Err("motion-vector scales must be finite and non-zero");
        }
        for (name, matrix) in [
            ("camera_view_to_clip", self.camera_view_to_clip.as_ref()),
            ("clip_to_camera_view", self.clip_to_camera_view.as_ref()),
            ("clip_to_prev_clip", self.clip_to_prev_clip.as_ref()),
            ("prev_clip_to_clip", self.prev_clip_to_clip.as_ref()),
        ] {
            if let Some(matrix) = matrix {
                if !matrix.iter().all(|v| v.is_finite()) {
                    return Err(match name {
                        "camera_view_to_clip" => "camera_view_to_clip matrix contains a non-finite value",
                        "clip_to_camera_view" => "clip_to_camera_view matrix contains a non-finite value",
                        "clip_to_prev_clip" => "clip_to_prev_clip matrix contains a non-finite value",
                        _ => "prev_clip_to_clip matrix contains a non-finite value",
                    });
                }
            }
        }
        for (name, value) in [
            ("camera_near", self.camera_near),
            ("camera_far", self.camera_far),
            ("camera_fov", self.camera_fov),
            ("camera_aspect_ratio", self.camera_aspect_ratio),
        ] {
            if let Some(value) = value {
                if !value.is_finite() || value <= 0.0 {
                    return Err(match name {
                        "camera_near" => "camera_near must be finite and positive",
                        "camera_far" => "camera_far must be finite and positive",
                        "camera_fov" => "camera_fov must be finite and positive",
                        _ => "camera_aspect_ratio must be finite and positive",
                    });
                }
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------
// Activation / evaluation errors.
//
// Every variant names the step that failed and the reason, in
// words the editor and MCP can show the user verbatim. The
// renderer falls back on any of these (never a panic, never a
// silent pretend-DLSS).
// ---------------------------------------------------------------------

/// A DLSS activation or evaluation failure: the step, the
/// reason, and what happens next (frame generation is off).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DlssError {
    /// The renderer is not on the Vulkan backend (no raw
    /// handles exist to hand NGX).
    NotVulkanBackend,
    /// No driver NGX core library was found
    /// (`libnvidia-ngx.so.1` / `nvngx.dll` absent — no NVIDIA
    /// driver installed, or not an NVIDIA machine).
    CoreNotFound,
    /// The core library exists but could not be loaded.
    CoreLoadFailed(String),
    /// The core library is missing a required NGX symbol.
    MissingCoreSymbol(&'static str),
    /// `NVSDK_NGX_VULKAN_Init_with_ProjectID` failed.
    InitFailed(NgxResult),
    /// `NVSDK_NGX_VULKAN_GetFeatureRequirements` failed.
    RequirementsFailed(NgxResult),
    /// NGX reports the feature is not supported on this
    /// system; `reason_bits` is the
    /// `NVSDK_NGX_FeatureRequirement::feature_supported`
    /// bitfield, `reasons` its decoded words.
    FeatureNotSupported {
        reason_bits: i32,
        reasons: Vec<String>,
    },
    /// `NVSDK_NGX_VULKAN_AllocateParameters` (and the
    /// `GetCapabilityParameters` / `GetParameters` fallbacks)
    /// all failed.
    AllocateParametersFailed(NgxResult),
    /// A parameter value could not be read back (capability
    /// query).
    ParameterGetFailed {
        name: &'static str,
        code: NgxResult,
    },
    /// The feature needs a scratch buffer of this size, and
    /// this build cannot provide one yet (no Vulkan scratch
    /// allocation exists). Honest blocker, not a silent skip.
    ScratchBufferRequired(usize),
    /// `NVSDK_NGX_VULKAN_CreateFeature` failed.
    CreateFeatureFailed(NgxResult),
    /// `NVSDK_NGX_VULKAN_EvaluateFeature` failed.
    EvaluateFailed(NgxResult),
    /// Per-frame inputs failed validation (message names the
    /// problem), or a call was made in the wrong state.
    InvalidInputs(&'static str),
    /// The session is not active (no feature created).
    NotActive,
    /// A dedicated-command-buffer step failed (pool, allocate,
    /// submit, fence wait).
    CommandBufferFailed(&'static str),
    /// The NGX data directory could not be created.
    DataPathFailed(String),
}

impl std::fmt::Display for DlssError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DlssError::NotVulkanBackend => write!(
                f,
                "DLSS failed at handle extraction: the renderer is not on the Vulkan backend, so there are no raw Vulkan handles to give NGX. Frame generation is off."
            ),
            DlssError::CoreNotFound => write!(
                f,
                "DLSS failed at core load: no driver NGX core library was found (libnvidia-ngx.so.1 on Linux, nvngx.dll on Windows) — no NVIDIA driver is installed on this machine. Frame generation is off."
            ),
            DlssError::CoreLoadFailed(e) => write!(
                f,
                "DLSS failed at core load: the driver NGX core library could not be loaded: {e}. Frame generation is off."
            ),
            DlssError::MissingCoreSymbol(s) => write!(
                f,
                "DLSS failed at core load: the driver NGX core is missing required symbol {s} (driver too old for SDK 310.9.16?). Frame generation is off."
            ),
            DlssError::InitFailed(code) => write!(
                f,
                "DLSS failed at NGX initialisation: NVSDK_NGX_VULKAN_Init_with_ProjectID returned {} ({}). Check the NGX log under the application-data path. Frame generation is off.",
                ngx_result_name(*code),
                code
            ),
            DlssError::RequirementsFailed(code) => write!(
                f,
                "DLSS failed at feature requirements: NVSDK_NGX_VULKAN_GetFeatureRequirements returned {} ({}). Frame generation is off.",
                ngx_result_name(*code),
                code
            ),
            DlssError::FeatureNotSupported {
                reason_bits,
                reasons,
            } => write!(
                f,
                "DLSS failed at feature requirements: NGX reports frame generation is not supported on this system (requirement bits {reason_bits:#x}: {}). Frame generation is off.",
                reasons.join("; ")
            ),
            DlssError::AllocateParametersFailed(code) => write!(
                f,
                "DLSS failed at parameter allocation: NVSDK_NGX_VULKAN_AllocateParameters returned {} ({}). Frame generation is off.",
                ngx_result_name(*code),
                code
            ),
            DlssError::ParameterGetFailed { name, code } => write!(
                f,
                "DLSS failed reading parameter {name}: NGX returned {} ({}). Frame generation is off.",
                ngx_result_name(*code),
                code
            ),
            DlssError::ScratchBufferRequired(size) => write!(
                f,
                "DLSS failed at feature creation: NGX needs a {size}-byte scratch buffer and this build cannot allocate one yet. Frame generation is off."
            ),
            DlssError::CreateFeatureFailed(code) => write!(
                f,
                "DLSS failed at feature creation: NVSDK_NGX_VULKAN_CreateFeature returned {} ({}). Frame generation is off.",
                ngx_result_name(*code),
                code
            ),
            DlssError::EvaluateFailed(code) => write!(
                f,
                "DLSS failed at frame evaluation: NVSDK_NGX_VULKAN_EvaluateFeature returned {} ({}). Frame generation is off for this frame.",
                ngx_result_name(*code),
                code
            ),
            DlssError::InvalidInputs(msg) => write!(
                f,
                "DLSS failed at input validation: {msg}. Frame generation is off."
            ),
            DlssError::NotActive => write!(
                f,
                "DLSS is not active: no DLSS-G feature has been created (activation did not run or failed). Frame generation is off."
            ),
            DlssError::CommandBufferFailed(step) => write!(
                f,
                "DLSS failed at command-buffer {step}: the dedicated NGX command buffer could not be recorded or submitted. Frame generation is off."
            ),
            DlssError::DataPathFailed(e) => write!(
                f,
                "DLSS failed at data-path setup: the NGX data directory could not be created: {e}. Frame generation is off."
            ),
        }
    }
}

impl std::error::Error for DlssError {}

impl From<DlssLoadError> for DlssError {
    fn from(err: DlssLoadError) -> Self {
        match err {
            DlssLoadError::NotFound => DlssError::CoreNotFound,
            DlssLoadError::LoadFailed(e) => DlssError::CoreLoadFailed(e),
            DlssLoadError::MissingSymbol(s) => DlssError::MissingCoreSymbol(s),
        }
    }
}

// ---------------------------------------------------------------------
// Dedicated NGX command buffers (ash, on the wgpu device).
//
// wgpu does not expose its own command buffers, so NGX work
// (feature creation + per-frame evaluation) records into a
// dedicated command buffer allocated from the raw `VkDevice`
// and submitted on the engine's own `VkQueue`. Same queue +
// same thread as the wgpu submits means submissions execute
// in order: scene render (wgpu) → NGX evaluate (here) →
// present (wgpu). The fence wait makes each submission
// synchronous — correctness first; pipelined (async) submit
// is follow-up work, not a correctness fix.
// ---------------------------------------------------------------------

/// One command pool + fence for NGX work, on the engine's
/// queue. The `ash::Device` is a clone of the wgpu HAL
/// device's handle (cheap: function pointers + handle).
#[cfg(not(target_family = "wasm"))]
pub struct NgxCommandContext {
    device: ash::Device,
    queue: ash::vk::Queue,
    pool: ash::vk::CommandPool,
    fence: ash::vk::Fence,
}

#[cfg(not(target_family = "wasm"))]
impl NgxCommandContext {
    /// Create the pool + fence. `device` is the wgpu HAL raw
    /// device; `queue` its raw queue; `queue_family` the queue
    /// family index from [`crate::Renderer::vulkan_handles`].
    pub fn new(
        device: &ash::Device,
        queue: ash::vk::Queue,
        queue_family: u32,
    ) -> Result<Self, DlssError> {
        // SAFETY: the pool/fence are created on a live device
        // with the engine's own queue family; the handles are
        // destroyed in `Drop` while the device is still alive.
        let pool_info = ash::vk::CommandPoolCreateInfo::default()
            .queue_family_index(queue_family)
            .flags(ash::vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
        let pool = unsafe { device.create_command_pool(&pool_info, None) }
            .map_err(|_| DlssError::CommandBufferFailed("create command pool"))?;
        let fence = unsafe {
            device.create_fence(&ash::vk::FenceCreateInfo::default(), None)
        }
        .map_err(|_| DlssError::CommandBufferFailed("create fence"))?;
        Ok(Self {
            device: device.clone(),
            queue,
            pool,
            fence,
        })
    }

    /// Record one NGX call into a fresh primary command buffer
    /// and submit it on the engine queue, waiting on the fence.
    /// Returns the NGX result the recorded call produced
    /// (`Ok` = the Vulkan submission itself worked; the caller
    /// checks `ngx_succeeded`). On infrastructure failure
    /// returns the step that failed.
    pub fn run(
        &self,
        record: impl FnOnce(ash::vk::CommandBuffer) -> NgxResult,
    ) -> Result<NgxResult, DlssError> {
        // SAFETY: every ash call below operates on the pool /
        // buffer / fence this context owns, on the engine's own
        // queue, from the render thread that also drives wgpu's
        // submits — no concurrent queue access exists.
        let device = &self.device;
        let alloc = ash::vk::CommandBufferAllocateInfo::default()
            .command_pool(self.pool)
            .level(ash::vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        let buffers = unsafe { device.allocate_command_buffers(&alloc) }
            .map_err(|_| DlssError::CommandBufferFailed("allocate command buffer"))?;
        let cmd = buffers[0];
        // Begin; on failure free the buffer and report.
        let begin = ash::vk::CommandBufferBeginInfo::default()
            .flags(ash::vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        if let Err(e) = unsafe { device.begin_command_buffer(cmd, &begin) } {
            unsafe { device.free_command_buffers(self.pool, &[cmd]) };
            let _ = e;
            return Err(DlssError::CommandBufferFailed("begin command buffer"));
        }
        let result = record(cmd);
        // End even when the NGX call failed — the buffer must
        // leave the recording state before it is freed.
        if let Err(e) = unsafe { device.end_command_buffer(cmd) } {
            unsafe { device.free_command_buffers(self.pool, &[cmd]) };
            let _ = e;
            return Err(DlssError::CommandBufferFailed("end command buffer"));
        }
        let cmd_buffers = [cmd];
        let submit = ash::vk::SubmitInfo::default().command_buffers(&cmd_buffers);
        if let Err(e) = unsafe { device.queue_submit(self.queue, &[submit], self.fence) } {
            unsafe { device.free_command_buffers(self.pool, &[cmd]) };
            let _ = e;
            return Err(DlssError::CommandBufferFailed("submit command buffer"));
        }
        // 10-second fence wait: NGX setup work is bounded; an
        // expiry is a real failure, not a hang to wait out.
        const FENCE_TIMEOUT_NS: u64 = 10_000_000_000;
        match unsafe { device.wait_for_fences(&[self.fence], true, FENCE_TIMEOUT_NS) } {
            Ok(()) => {}
            Err(e) => {
                let _ = e;
                unsafe { device.free_command_buffers(self.pool, &[cmd]) };
                return Err(DlssError::CommandBufferFailed(
                    "fence wait timed out (10 s)",
                ));
            }
        }
        if let Err(e) = unsafe { device.reset_fences(&[self.fence]) } {
            let _ = e;
            unsafe { device.free_command_buffers(self.pool, &[cmd]) };
            return Err(DlssError::CommandBufferFailed("reset fence"));
        }
        unsafe { device.free_command_buffers(self.pool, &[cmd]) };
        Ok(result)
    }
}

#[cfg(not(target_family = "wasm"))]
impl Drop for NgxCommandContext {
    fn drop(&mut self) {
        // Best effort: the device is alive here (the session
        // drops before the renderer device — see the field
        // order on `Renderer`).
        unsafe {
            self.device.destroy_fence(self.fence, None);
            self.device.destroy_command_pool(self.pool, None);
        }
    }
}

/// The Vulkan host the NGX session needs: the raw handles
/// out of the wgpu device ([`crate::Renderer::vulkan_handles`]
/// — verified to exist; no new HAL extraction was needed)
/// plus the raw queue the dedicated NGX command buffers
/// submit on. All handles stay valid while the renderer
/// lives; the session must drop before the renderer does.
#[cfg(not(target_family = "wasm"))]
#[derive(Debug, Clone, Copy)]
pub struct DlssHost {
    /// Raw `VkInstance` / `VkPhysicalDevice` / `VkDevice` +
    /// queue family + queue index.
    pub handles: vr_xr::openxr_backend::VulkanHandles,
    /// Raw `VkQueue` for the NGX command buffers.
    pub queue: ash::vk::Queue,
}

// ---------------------------------------------------------------------
// The DLSS session: the activation state machine.
//
// States: (no session) → core loaded → NGX initialised →
// parameters allocated → feature created (Ready) → per-frame
// evaluate. Any step failing destroys the partial state and
// returns the error; the renderer falls back. `Drop` tears
// down in reverse order (release feature → destroy params →
// shutdown), never panics, and ignores NGX teardown results
// (there is nothing useful to do with them at drop time).
// ---------------------------------------------------------------------

/// A live DLSS-G session: NGX initialised, feature created,
/// ready to evaluate frames. Created by
/// [`DlssSession::activate`]; call [`DlssSession::evaluate`]
/// once per rendered frame with the frame's inputs.
#[cfg(not(target_family = "wasm"))]
pub struct DlssSession {
    core: DlssCoreLoader,
    /// The created DLSS-G feature handle (null until created).
    feature_handle: *mut core::ffi::c_void,
    /// The parameter map (owned; destroyed on teardown).
    params: *mut core::ffi::c_void,
    /// Dedicated NGX command buffers.
    cmd: Option<NgxCommandContext>,
    /// True once NGX init succeeded (drives shutdown).
    initialised: bool,
    /// True once the feature was created (drives release).
    feature_created: bool,
    /// Frame size the feature was created for (evaluate must
    /// match it; a size change needs re-activation).
    width: u32,
    height: u32,
    /// Backbuffer `VkFormat` the feature was created for.
    backbuffer_format: u32,
    /// Counts evaluated real frames; sent as
    /// `DLSSG.BackbufferFrameID` (must increment per
    /// backbuffer frame, even while FG is off — the session
    /// starts counting at activation).
    frame_counter: u64,
}

// The session only holds a library handle, function pointers,
// raw NGX/Vulkan handles and an `ash::Device` clone. The raw
// pointers are only ever passed through to NGX on the render
// thread while the renderer lives (same justification as
// `VulkanHandles` in vr-xr) — the struct itself is plain data.
#[cfg(not(target_family = "wasm"))]
unsafe impl Send for DlssSession {}

// The session only holds a library handle, function pointers,
// raw NGX/Vulkan handles and an `ash::Device` clone — all
// `Send`. (It is used behind a `Mutex` on the renderer, so
// `Send` is what matters.)
#[cfg(not(target_family = "wasm"))]
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<DlssSession>();
};

#[cfg(not(target_family = "wasm"))]
impl DlssSession {
    /// Activate DLSS: load the driver NGX core, initialise it
    /// for this engine's project id, check the frame-gen
    /// feature requirements, allocate the parameter map, and
    /// create the DLSS-G feature for `width` x `height` with
    /// backbuffer format `backbuffer_format` (a raw `VkFormat`
    /// value, e.g. 43 = R8G8B8A8_SRGB).
    ///
    /// `host` carries the raw Vulkan handles + queue;
    /// `device` is the wgpu HAL raw device (for the dedicated
    /// command buffers); `data_path` is the writable NGX data
    /// directory ([`ngx_data_path`]).
    ///
    /// On ANY failure returns the step + reason as a
    /// [`DlssError`] and leaves no partial NGX state behind.
    /// The caller (renderer) falls back to Off / FSR and shows
    /// the error to the user.
    pub fn activate(
        host: &DlssHost,
        device: &ash::Device,
        data_path: &Path,
        width: u32,
        height: u32,
        backbuffer_format: u32,
    ) -> Result<Self, DlssError> {
        if width == 0 || height == 0 || backbuffer_format == 0 {
            return Err(DlssError::InvalidInputs(
                "DLSS activation needs a non-zero frame size and backbuffer format",
            ));
        }
        if host.handles.instance.is_null()
            || host.handles.physical_device.is_null()
            || host.handles.device.is_null()
        {
            return Err(DlssError::NotVulkanBackend);
        }
        // 1. Load the driver NGX core.
        let core = unsafe { DlssCoreLoader::load_default() }?;
        // 2. Data path (NGX needs a writable directory).
        std::fs::create_dir_all(data_path)
            .map_err(|e| DlssError::DataPathFailed(e.to_string()))?;
        let data_path_wide = to_ngx_wide(&data_path.to_string_lossy());
        // 3. Feature search paths: the vendored snippet dir, so
        // the core can load the DLSS-G feature DLL.
        let search_paths: Vec<PathBuf> =
            vendored_feature_dir().into_iter().collect();
        let common = NgxFeatureCommonInfoOwned::new(&search_paths);
        // 4. Init with the project id.
        let project_id =
            std::ffi::CString::new(SPARK_NGX_PROJECT_ID).expect("project id is ASCII");
        let engine_version =
            std::ffi::CString::new(SPARK_NGX_ENGINE_VERSION).expect("version is ASCII");
        let init_result = unsafe {
            (core.init_with_project_id)(
                project_id.as_ptr(),
                NGX_ENGINE_TYPE_CUSTOM,
                engine_version.as_ptr(),
                data_path_wide.as_ptr(),
                host.handles.instance as *mut core::ffi::c_void,
                host.handles.physical_device as *mut core::ffi::c_void,
                host.handles.device as *mut core::ffi::c_void,
                std::ptr::null(),
                std::ptr::null(),
                &common.info,
                NGX_API_VERSION,
            )
        };
        if !ngx_succeeded(init_result) {
            return Err(DlssError::InitFailed(init_result));
        }
        let mut session = Self {
            core,
            feature_handle: std::ptr::null_mut(),
            params: std::ptr::null_mut(),
            cmd: None,
            initialised: true,
            feature_created: false,
            width,
            height,
            backbuffer_format,
            frame_counter: 0,
        };
        // From here on, any failure tears the session down.
        if let Err(e) = session.activate_inner(host, device, &common.info, &data_path_wide)
        {
            session.teardown();
            return Err(e);
        }
        Ok(session)
    }

    /// Steps 5–9 of activation, after init: requirements →
    /// parameters → create-time parameters → scratch check →
    /// feature creation. Runs with `self` already marked
    /// initialised so `teardown` cleans up on error.
    fn activate_inner(
        &mut self,
        host: &DlssHost,
        device: &ash::Device,
        common_info: &NgxFeatureCommonInfo,
        data_path_wide: &[NgxWChar],
    ) -> Result<(), DlssError> {
        // 5. Feature requirements (needs no init, but is
        // meaningful only once the core is loaded).
        let project_id =
            std::ffi::CString::new(SPARK_NGX_PROJECT_ID).expect("project id is ASCII");
        let engine_version =
            std::ffi::CString::new(SPARK_NGX_ENGINE_VERSION).expect("version is ASCII");
        let discovery = NgxFeatureDiscoveryInfo::frame_generation(
            project_id.as_ptr(),
            engine_version.as_ptr(),
            data_path_wide.as_ptr(),
            common_info,
        );
        let mut requirement = NgxFeatureRequirement {
            feature_supported: 0,
            min_hw_architecture: 0,
            min_os_version: [0; 255],
        };
        let req_result = unsafe {
            (self.core.get_feature_requirements)(
                host.handles.instance as *mut core::ffi::c_void,
                host.handles.physical_device as *mut core::ffi::c_void,
                &discovery,
                &mut requirement,
            )
        };
        if !ngx_succeeded(req_result) {
            return Err(DlssError::RequirementsFailed(req_result));
        }
        if requirement.feature_supported != 0 {
            let reasons = requirement
                .unsupported_reasons()
                .into_iter()
                .map(str::to_string)
                .collect();
            return Err(DlssError::FeatureNotSupported {
                reason_bits: requirement.feature_supported,
                reasons,
            });
        }
        // 6. Parameter map (capability-populated when the core
        // offers it; plain allocation otherwise; the deprecated
        // getter only when allocation reports an old driver).
        let mut params: *mut core::ffi::c_void = std::ptr::null_mut();
        let alloc_result = if let Some(get_caps) = self.core.get_capability_parameters {
            unsafe { get_caps(&mut params) }
        } else {
            unsafe { (self.core.allocate_parameters)(&mut params) }
        };
        if !ngx_succeeded(alloc_result) {
            if alloc_result == NGX_FAIL_OUT_OF_DATE {
                if let Some(get_params) = self.core.get_parameters {
                    params = std::ptr::null_mut();
                    let fallback = unsafe { get_params(&mut params) };
                    if !ngx_succeeded(fallback) {
                        return Err(DlssError::AllocateParametersFailed(fallback));
                    }
                } else {
                    return Err(DlssError::AllocateParametersFailed(alloc_result));
                }
            } else {
                return Err(DlssError::AllocateParametersFailed(alloc_result));
            }
        }
        if params.is_null() {
            return Err(DlssError::AllocateParametersFailed(
                NGX_FAIL_INVALID_PARAMETER,
            ));
        }
        self.params = params;
        let params_map = NgxParams::new(params, &self.core);
        // 7. Create-time parameters: size, format, and which
        // resources the application always provides. HUD-less
        // is deliberately NOT in AlwaysProvided (it is
        // optional per frame); the required resources are
        // assumed always-provided by NGX regardless.
        params_map.set_ui(PARAM_WIDTH, self.width)?;
        params_map.set_ui(PARAM_HEIGHT, self.height)?;
        params_map.set_ui(PARAM_DLSSG_WIDTH, self.width)?;
        params_map.set_ui(PARAM_DLSSG_HEIGHT, self.height)?;
        params_map.set_ui(PARAM_DLSSG_BACKBUFFER_FORMAT, self.backbuffer_format)?;
        params_map.set_ui(
            PARAM_DLSSG_RESOURCE_ALWAYS_PROVIDED,
            DLSSG_FLAG_BACKBUFFER
                | DLSSG_FLAG_MVECS
                | DLSSG_FLAG_DEPTH
                | DLSSG_FLAG_OUTPUT_INTERPOLATED,
        )?;
        params_map.set_ui(PARAM_DLSSG_RESOURCE_NEVER_PROVIDED, 0)?;
        // Optional capability read-back (informational: proves
        // the parameter round-trip works on the real core; a
        // failure here is not fatal — the feature creation
        // below is the real test).
        let _ = params_map.get_ui(PARAM_FRAME_GENERATION_AVAILABLE);
        // 8. Scratch buffer: DLSS-G does not use one (per the
        // header: "Most current NGX features do not use scratch
        // buffers"). If this core says otherwise, fail loudly
        // instead of creating a feature that cannot run.
        if let Some(get_scratch) = self.core.get_scratch_buffer_size {
            let mut size: usize = 0;
            let scratch_result = unsafe {
                get_scratch(
                    NGX_FEATURE_FRAME_GENERATION,
                    params,
                    &mut size,
                )
            };
            if ngx_succeeded(scratch_result) && size > 0 {
                return Err(DlssError::ScratchBufferRequired(size));
            }
        }
        // 9. Dedicated command buffers, then feature creation.
        let cmd = NgxCommandContext::new(
            device,
            host.queue,
            host.handles.queue_family_index,
        )?;
        self.cmd = Some(cmd);
        let create_feature = self.core.create_feature;
        let feature_handle_ptr = &mut self.feature_handle;
        let params_ptr = params;
        let cmd_ref = self.cmd.as_ref().expect("command context just created");
        let create_result = cmd_ref.run(|cmd_buffer| unsafe {
            create_feature(
                cmd_buffer.as_raw() as *mut core::ffi::c_void,
                NGX_FEATURE_FRAME_GENERATION,
                params_ptr,
                feature_handle_ptr as *mut *mut core::ffi::c_void,
            )
        })?;
        if !ngx_succeeded(create_result) {
            return Err(DlssError::CreateFeatureFailed(create_result));
        }
        if self.feature_handle.is_null() {
            return Err(DlssError::CreateFeatureFailed(
                NGX_FAIL_UNABLE_TO_INITIALIZE_FEATURE,
            ));
        }
        self.feature_created = true;
        Ok(())
    }

    /// The frame size this session was created for.
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// True when the session was created for this size.
    pub fn matches_size(&self, width: u32, height: u32) -> bool {
        self.width == width && self.height == height
    }

    /// True when the feature exists and frames can be
    /// evaluated.
    pub fn is_ready(&self) -> bool {
        self.initialised && self.feature_created && !self.feature_handle.is_null()
    }

    /// Evaluate DLSS frame generation for one rendered frame.
    /// Call once per frame, after the scene (colour, motion
    /// vectors, depth, HUD-less) is rendered and before the
    /// interpolated frame is presented. The interpolated frame
    /// lands in `inputs.output_interpolated` on the GPU; the
    /// call returns once the NGX work is submitted and fenced
    /// (see [`NgxCommandContext`]).
    ///
    /// On an NGX evaluate failure the session stays alive for
    /// retry (a bad frame does not kill the feature); the
    /// caller falls back to presenting the real frame. A
    /// `FeatureNotFound` / `NotInitialized` result deactivates
    /// the session (the feature is gone — re-activation is the
    /// only way back).
    pub fn evaluate(&mut self, inputs: &DlssFrameInputs) -> Result<(), DlssError> {
        if !self.is_ready() {
            return Err(DlssError::NotActive);
        }
        inputs
            .validate()
            .map_err(DlssError::InvalidInputs)?;
        if inputs.width != self.width || inputs.height != self.height {
            return Err(DlssError::InvalidInputs(
                "frame size does not match the size the DLSS feature was created for — re-activate DLSS at the new size",
            ));
        }
        // Resource structs live on this stack for the whole
        // call; NGX reads them synchronously during
        // EvaluateFeature.
        let colour = inputs.colour.to_ngx_resource();
        let mvecs = inputs.motion_vectors.to_ngx_resource();
        let depth = inputs.depth.to_ngx_resource_depth();
        let hud_less = inputs.hud_less.map(|h| h.to_ngx_resource());
        let output = inputs.output_interpolated.to_ngx_resource();
        let output_real = inputs.output_real.map(|o| o.to_ngx_resource());
        let params = NgxParams::new(self.params, &self.core);
        // Per-frame inputs (nvsdk_ngx_defs_dlssg.h).
        params.set_void_ptr(
            PARAM_DLSSG_BACKBUFFER,
            &colour as *const NgxResourceVk as *mut core::ffi::c_void,
        )?;
        params.set_void_ptr(
            PARAM_DLSSG_MVECS,
            &mvecs as *const NgxResourceVk as *mut core::ffi::c_void,
        )?;
        params.set_void_ptr(
            PARAM_DLSSG_DEPTH,
            &depth as *const NgxResourceVk as *mut core::ffi::c_void,
        )?;
        if let Some(hud_less) = &hud_less {
            params.set_void_ptr(
                PARAM_DLSSG_HUDLESS,
                hud_less as *const NgxResourceVk as *mut core::ffi::c_void,
            )?;
        }
        params.set_void_ptr(
            PARAM_DLSSG_OUTPUT_INTERPOLATED,
            &output as *const NgxResourceVk as *mut core::ffi::c_void,
        )?;
        if let Some(output_real) = &output_real {
            params.set_void_ptr(
                PARAM_DLSSG_OUTPUT_REAL,
                output_real as *const NgxResourceVk as *mut core::ffi::c_void,
            )?;
        }
        params.set_f(PARAM_DLSSG_JITTER_X, inputs.jitter_x)?;
        params.set_f(PARAM_DLSSG_JITTER_Y, inputs.jitter_y)?;
        params.set_f(PARAM_DLSSG_MVEC_SCALE_X, inputs.mvec_scale_x)?;
        params.set_f(PARAM_DLSSG_MVEC_SCALE_Y, inputs.mvec_scale_y)?;
        params.set_ui(PARAM_DLSSG_RESET, u32::from(inputs.reset))?;
        params.set_ull(PARAM_DLSSG_BACKBUFFER_FRAME_ID, self.frame_counter)?;
        // 2x frame generation: one interpolated frame per real
        // pair (MultiFrameCount 1, index 1). Multi-frame (3x/4x)
        // is a follow-up, not a silent default.
        params.set_ui(PARAM_DLSSG_MULTI_FRAME_COUNT, 1)?;
        params.set_ui(PARAM_DLSSG_MULTI_FRAME_INDEX, 1)?;
        if let Some(matrix) = &inputs.camera_view_to_clip {
            params.set_void_ptr(
                PARAM_DLSSG_CAMERA_VIEW_TO_CLIP,
                matrix.as_ptr() as *mut core::ffi::c_void,
            )?;
        }
        if let Some(matrix) = &inputs.clip_to_camera_view {
            params.set_void_ptr(
                PARAM_DLSSG_CLIP_TO_CAMERA_VIEW,
                matrix.as_ptr() as *mut core::ffi::c_void,
            )?;
        }
        if let Some(matrix) = &inputs.clip_to_prev_clip {
            params.set_void_ptr(
                PARAM_DLSSG_CLIP_TO_PREV_CLIP,
                matrix.as_ptr() as *mut core::ffi::c_void,
            )?;
        }
        if let Some(matrix) = &inputs.prev_clip_to_clip {
            params.set_void_ptr(
                PARAM_DLSSG_PREV_CLIP_TO_CLIP,
                matrix.as_ptr() as *mut core::ffi::c_void,
            )?;
        }
        if let Some(near) = inputs.camera_near {
            params.set_f(PARAM_DLSSG_CAMERA_NEAR, near)?;
        }
        if let Some(far) = inputs.camera_far {
            params.set_f(PARAM_DLSSG_CAMERA_FAR, far)?;
        }
        if let Some(fov) = inputs.camera_fov {
            params.set_f(PARAM_DLSSG_CAMERA_FOV, fov)?;
        }
        if let Some(aspect) = inputs.camera_aspect_ratio {
            params.set_f(PARAM_DLSSG_CAMERA_ASPECT, aspect)?;
        }
        params.set_ui(
            PARAM_DLSSG_COLOR_BUFFERS_HDR,
            u32::from(inputs.color_buffers_hdr),
        )?;
        params.set_ui(PARAM_DLSSG_DEPTH_INVERTED, u32::from(inputs.depth_inverted))?;
        params.set_ui(
            PARAM_DLSSG_CAMERA_MOTION_INCLUDED,
            u32::from(inputs.camera_motion_included),
        )?;
        params.set_ui(
            PARAM_DLSSG_ORTHO_PROJECTION,
            u32::from(inputs.ortho_projection),
        )?;
        params.set_ui(
            PARAM_DLSSG_NOT_RENDERING_GAME_FRAMES,
            0, // The session evaluates real game frames only.
        )?;
        // Evaluate on the dedicated command buffer.
        let evaluate = self.core.evaluate_feature;
        let handle = self.feature_handle as *const core::ffi::c_void;
        let params_ptr = self.params as *const core::ffi::c_void;
        let cmd_ref = self.cmd.as_ref().ok_or(DlssError::NotActive)?;
        let result = cmd_ref.run(|cmd_buffer| unsafe {
            evaluate(
                cmd_buffer.as_raw() as *mut core::ffi::c_void,
                handle,
                params_ptr,
                std::ptr::null(),
            )
        })?;
        if !ngx_succeeded(result) {
            if result == NGX_FAIL_FEATURE_NOT_FOUND
                || result == NGX_FAIL_NOT_INITIALIZED
            {
                // The feature is gone; the session cannot
                // recover by retrying. Deactivate (the caller
                // sees the error and falls back; re-activation
                // is a fresh `activate`).
                self.teardown();
            }
            return Err(DlssError::EvaluateFailed(result));
        }
        self.frame_counter = self.frame_counter.wrapping_add(1);
        Ok(())
    }

    /// Tear the session down in reverse order: release the
    /// feature, destroy the parameter map, shut NGX down.
    /// Idempotent; never panics; NGX teardown results are
    /// ignored (nothing useful can be done with them here).
    /// The command context drops after this (its own `Drop`
    /// destroys the pool + fence).
    fn teardown(&mut self) {
        if self.feature_created && !self.feature_handle.is_null() {
            unsafe {
                (self.core.release_feature)(self.feature_handle);
            }
            self.feature_handle = std::ptr::null_mut();
            self.feature_created = false;
        }
        if !self.params.is_null() {
            unsafe {
                (self.core.destroy_parameters)(self.params);
            }
            self.params = std::ptr::null_mut();
        }
        if self.initialised {
            unsafe {
                (self.core.shutdown1)(std::ptr::null_mut());
            }
            self.initialised = false;
        }
        self.cmd = None;
    }

    /// Deactivate explicitly (same as dropping the session).
    /// After this the session must not be used.
    pub fn deactivate(mut self) {
        self.teardown();
    }
}

#[cfg(not(target_family = "wasm"))]
impl Drop for DlssSession {
    fn drop(&mut self) {
        self.teardown();
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;

    fn test_image(width: u32, height: u32, read_write: bool) -> NgxImageResource {
        // Non-null dummy handles (never dereferenced — the
        // validation tests never call NGX).
        NgxImageResource {
            image: 0x1000 as *mut core::ffi::c_void,
            image_view: 0x2000 as *mut core::ffi::c_void,
            format: 43,
            width,
            height,
            read_write,
        }
    }

    fn valid_inputs() -> DlssFrameInputs {
        DlssFrameInputs {
            width: 1920,
            height: 1080,
            colour: test_image(1920, 1080, false),
            motion_vectors: test_image(1920, 1080, false),
            depth: test_image(1920, 1080, false),
            hud_less: Some(test_image(1920, 1080, false)),
            output_interpolated: test_image(1920, 1080, true),
            output_real: None,
            jitter_x: 0.0,
            jitter_y: 0.0,
            frame_time_seconds: 1.0 / 60.0,
            mvec_scale_x: 1.0,
            mvec_scale_y: 1.0,
            backbuffer_frame_id: 42,
            reset: false,
            camera_view_to_clip: None,
            clip_to_camera_view: None,
            clip_to_prev_clip: None,
            prev_clip_to_clip: None,
            camera_near: Some(0.1),
            camera_far: Some(1000.0),
            camera_fov: Some(1.2),
            camera_aspect_ratio: Some(16.0 / 9.0),
            color_buffers_hdr: false,
            depth_inverted: false,
            camera_motion_included: true,
            ortho_projection: false,
        }
    }

    #[test]
    fn ngx_success_is_one_not_zero() {
        // The SDK's Success is 0x1. A zero result is NOT
        // success — an earlier version of this module had it
        // backwards, which would have inverted every NGX call.
        assert_eq!(NGX_SUCCESS, 0x1);
        assert!(ngx_succeeded(NGX_SUCCESS));
        assert!(ngx_succeeded(0x1));
        // The SDK's own SUCCEED macro only excludes the Fail
        // range, so 0 also "succeeds" by that test — 0 is not a
        // value any NGX function returns (Success is 0x1), and
        // the session's null-handle checks cover the anomalous
        // case. What matters: every FAIL_* code fails.
        assert!(ngx_succeeded(0), "SDK macro: 0 is outside the Fail range");
        assert!(!ngx_succeeded(NGX_FAIL_FEATURE_NOT_SUPPORTED));
        assert!(!ngx_succeeded(NGX_FAIL));
        assert!(!ngx_succeeded(NGX_FAIL_INVALID_PARAMETER));
        assert_eq!(ngx_result_name(NGX_SUCCESS), "Success");
        assert_eq!(
            ngx_result_name(NGX_FAIL_FEATURE_NOT_SUPPORTED),
            "FAIL_FeatureNotSupported"
        );
        assert!(ngx_result_name(0x1234).contains("0x1234"));
    }

    #[test]
    fn ngx_struct_layouts_match_the_sdk_headers() {
        // A drift here would silently corrupt an NGX call.
        assert_eq!(std::mem::size_of::<NgxPathListInfo>(), 16);
        assert_eq!(std::mem::size_of::<NgxLoggingInfo>(), 16);
        assert_eq!(std::mem::size_of::<NgxFeatureCommonInfo>(), 40);
        assert_eq!(std::mem::size_of::<NgxFeatureDiscoveryInfo>(), 56);
        assert_eq!(std::mem::size_of::<NgxFeatureRequirement>(), 264);
        assert_eq!(std::mem::size_of::<NgxImageSubresourceRange>(), 20);
        assert_eq!(std::mem::size_of::<NgxImageViewInfoVk>(), 48);
        assert_eq!(std::mem::size_of::<NgxBufferInfoVk>(), 16);
        assert_eq!(std::mem::size_of::<NgxResourceVk>(), 56);
    }

    #[test]
    fn project_id_is_a_stable_guid() {
        // GUID-like: 8-4-4-4-12 hex, as the driver validates.
        let parts: Vec<&str> = SPARK_NGX_PROJECT_ID.split('-').collect();
        assert_eq!(
            parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
            [8, 4, 4, 4, 12],
            "project id must be GUID-like: {SPARK_NGX_PROJECT_ID}"
        );
        assert!(parts.iter().all(|p| p.chars().all(|c| c.is_ascii_hexdigit())));
        assert!(!SPARK_NGX_ENGINE_VERSION.is_empty());
    }

    #[test]
    fn wide_strings_are_nul_terminated() {
        let wide = to_ngx_wide("ngx");
        assert_eq!(wide.last(), Some(&0));
        assert_eq!(wide.len(), 4);
        assert_eq!(to_ngx_wide("").len(), 1);
    }

    #[test]
    fn probe_never_claims_dlss_without_an_nvidia_gpu() {
        // Every non-NVIDIA vendor must report NoNvidiaGpu (or
        // UnsupportedPlatform off Windows/Linux x86_64) — never
        // LibraryLoaded, never Ready.
        for vendor in [
            GpuVendor::Amd,
            GpuVendor::Intel,
            GpuVendor::Other,
            GpuVendor::Unknown,
        ] {
            let status = probe_dlss(vendor);
            assert!(
                matches!(
                    status,
                    DlssStatus::NoNvidiaGpu | DlssStatus::UnsupportedPlatform
                ),
                "vendor {vendor:?} probed as {status:?}"
            );
            assert!(!status.can_generate_frames());
            assert!(!status.runtime_present());
            assert!(!status.describe().is_empty());
        }
    }

    #[test]
    fn probe_on_this_vm_reports_no_nvidia_gpu() {
        // This VM has no NVIDIA GPU (llvmpipe): the probe must say
        // so honestly instead of trying to load anything.
        let status = probe_dlss(GpuVendor::Unknown);
        assert_eq!(
            status,
            DlssStatus::NoNvidiaGpu,
            "llvmpipe VM must probe NoNvidiaGpu, got {status:?}"
        );
    }

    #[test]
    fn loader_rejects_a_missing_file_without_panicking() {
        let missing = Path::new("/definitely/not/here/libnvidia-ngx-dlssg.so");
        let result = unsafe { DlssLoader::load_from_path(missing) };
        assert_eq!(result.unwrap_err(), DlssLoadError::NotFound);
    }

    #[test]
    fn loader_rejects_a_non_ngx_library() {
        // A real shared library without any NGX symbols must fail
        // with MissingSymbol, not a crash and not a false success.
        #[cfg(target_os = "linux")]
        let non_ngx = Path::new("/lib/x86_64-linux-gnu/libc.so.6");
        #[cfg(target_os = "windows")]
        let non_ngx = Path::new("C:\\Windows\\System32\\kernel32.dll");
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        let non_ngx = Path::new("/nonexistent");
        if !non_ngx.exists() {
            eprintln!("SKIP: non-NGX probe library not present at {}", non_ngx.display());
            return;
        }
        let result = unsafe { DlssLoader::load_from_path(non_ngx) };
        assert!(
            matches!(result, Err(DlssLoadError::MissingSymbol(_))),
            "non-NGX library must fail with MissingSymbol, got {result:?}"
        );
    }

    #[test]
    fn loader_loads_the_vendored_runtime_when_present() {
        // The real proof the vendored binary is intact and the
        // symbol names are right: dlopen it and resolve every
        // required NGX entry point — no GPU needed. If the vendor
        // dir is absent (a machine without the SDK) this passes
        // with a note instead of failing: the build must not
        // depend on the SDK being present.
        let Some(path) = vendored_runtime_path() else {
            eprintln!("SKIP: no vendored runtime for this platform");
            return;
        };
        if !path.exists() {
            eprintln!(
                "SKIP: vendored DLSS runtime absent at {} (build without SDK)",
                path.display()
            );
            return;
        }
        let loader = unsafe { DlssLoader::load_from_path(&path) }
            .expect("vendored DLSS-G runtime must load and export all NGX symbols");
        // The resolved entry points must be non-null addresses.
        assert!(loader.vulkan_init as usize != 0);
        assert!(loader.vulkan_init_ext as usize != 0);
        assert!(loader.vulkan_init_ext2 as usize != 0);
        assert!(loader.vulkan_create_feature as usize != 0);
        assert!(loader.vulkan_create_feature1 as usize != 0);
        assert!(loader.vulkan_evaluate_feature as usize != 0);
        assert!(loader.vulkan_get_feature_requirements as usize != 0);
        assert!(loader.vulkan_release_feature as usize != 0);
        assert!(loader.vulkan_shutdown as usize != 0);
        assert!(loader.vulkan_shutdown1 as usize != 0);
        assert!(loader.vulkan_get_scratch_buffer_size as usize != 0);
        assert!(loader.get_api_version as usize != 0);
        // Sanity: the loaded library really is the DLSS-G runtime,
        // not some other .so that happens to export these names —
        // its filename carries the SDK version.
        assert!(
            path.to_string_lossy().contains(DLSS_SDK_VERSION),
            "vendored runtime path must carry SDK version {DLSS_SDK_VERSION}"
        );
    }

    #[test]
    fn every_status_describes_itself_honestly() {
        for status in [
            DlssStatus::UnsupportedPlatform,
            DlssStatus::NoNvidiaGpu,
            DlssStatus::LibraryNotFound,
            DlssStatus::LibraryLoadFailed,
            DlssStatus::LibraryLoaded,
            DlssStatus::Ready,
        ] {
            let text = status.describe();
            assert!(!text.is_empty(), "{status:?} has an empty description");
            // Only Ready may claim generation is active.
            assert_eq!(
                status.can_generate_frames(),
                matches!(status, DlssStatus::Ready),
                "{status:?}"
            );
            assert_eq!(
                status.runtime_present(),
                matches!(
                    status,
                    DlssStatus::LibraryLoaded | DlssStatus::Ready
                ),
                "{status:?}"
            );
        }
    }

    #[test]
    fn required_snippet_symbol_list_matches_the_loader() {
        // If someone adds a symbol to the loader without adding it
        // here (or vice versa), this fails and forces the two to
        // be reconciled — the set is the contract with the NGX ABI.
        assert_eq!(
            REQUIRED_SNIPPET_SYMBOLS,
            [
                "NVSDK_NGX_VULKAN_Init",
                "NVSDK_NGX_VULKAN_Init_Ext",
                "NVSDK_NGX_VULKAN_Init_Ext2",
                "NVSDK_NGX_VULKAN_CreateFeature",
                "NVSDK_NGX_VULKAN_CreateFeature1",
                "NVSDK_NGX_VULKAN_EvaluateFeature",
                "NVSDK_NGX_VULKAN_GetFeatureRequirements",
                "NVSDK_NGX_VULKAN_ReleaseFeature",
                "NVSDK_NGX_VULKAN_Shutdown",
                "NVSDK_NGX_VULKAN_Shutdown1",
                "NVSDK_NGX_VULKAN_GetScratchBufferSize",
                "NVSDK_NGX_GetAPIVersion",
            ]
        );
    }

    #[test]
    fn unix_only_probe_paths_use_the_vendored_soname() {
        // The candidate list must include the vendored soname
        // (versioned) before falling back to the bare name, so a
        // packaged build finds its own runtime first.
        #[cfg(target_os = "linux")]
        {
            use std::ffi::OsStr;
            use std::os::unix::ffi::OsStrExt;
            let candidates = default_candidates();
            let vendored = candidates.iter().find(|p| {
                p.file_name()
                    .is_some_and(|n| n == OsStr::from_bytes(b"libnvidia-ngx-dlssg.so.310.9.16"))
            });
            assert!(
                vendored.is_some(),
                "candidate list must contain the vendored soname: {candidates:?}"
            );
        }
    }

    #[test]
    fn core_loader_fails_cleanly_without_a_driver() {
        // This VM has no NVIDIA driver, so no NGX core library
        // exists: the load must fail with NotFound — the first
        // activation step — not a crash and not a false success.
        let result = unsafe { DlssCoreLoader::load_default() };
        assert_eq!(
            result.unwrap_err(),
            DlssLoadError::NotFound,
            "no driver NGX core may exist on this VM"
        );
        // The candidate list names the driver core explicitly.
        let candidates = core_candidates();
        assert!(
            candidates.iter().any(|p| p
                .file_name()
                .is_some_and(|n| n == "libnvidia-ngx.so.1")),
            "core candidates must include libnvidia-ngx.so.1: {candidates:?}"
        );
    }

    #[test]
    fn required_core_symbol_list_is_the_app_facing_api() {
        // The session's contract with the driver core: init by
        // project id, parameter allocation, requirements,
        // create / evaluate / release, shutdown.
        assert_eq!(
            REQUIRED_CORE_SYMBOLS,
            [
                "NVSDK_NGX_VULKAN_Init_with_ProjectID",
                "NVSDK_NGX_VULKAN_AllocateParameters",
                "NVSDK_NGX_VULKAN_DestroyParameters",
                "NVSDK_NGX_VULKAN_GetFeatureRequirements",
                "NVSDK_NGX_VULKAN_CreateFeature",
                "NVSDK_NGX_VULKAN_EvaluateFeature",
                "NVSDK_NGX_VULKAN_ReleaseFeature",
                "NVSDK_NGX_VULKAN_Shutdown1",
            ]
        );
    }

    #[test]
    fn every_dlss_error_names_its_step() {
        // The failure message is the user-facing surface: each
        // variant must name the step and say frame generation
        // is off. (FeatureNotSupported carries decoded reasons.)
        let errors = [
            DlssError::NotVulkanBackend,
            DlssError::CoreNotFound,
            DlssError::CoreLoadFailed("dlopen failed".to_string()),
            DlssError::MissingCoreSymbol("NVSDK_NGX_VULKAN_Init_with_ProjectID"),
            DlssError::InitFailed(NGX_FAIL_FEATURE_NOT_SUPPORTED),
            DlssError::RequirementsFailed(NGX_FAIL_PLATFORM_ERROR),
            DlssError::FeatureNotSupported {
                reason_bits: 4,
                reasons: vec!["adapter unsupported (needs an RTX GPU)".to_string()],
            },
            DlssError::AllocateParametersFailed(NGX_FAIL_OUT_OF_DATE),
            DlssError::ParameterGetFailed {
                name: PARAM_FRAME_GENERATION_AVAILABLE,
                code: NGX_FAIL_INVALID_PARAMETER,
            },
            DlssError::ScratchBufferRequired(4096),
            DlssError::CreateFeatureFailed(NGX_FAIL_UNABLE_TO_INITIALIZE_FEATURE),
            DlssError::EvaluateFailed(NGX_FAIL_INVALID_PARAMETER),
            DlssError::InvalidInputs("test message"),
            DlssError::NotActive,
            DlssError::CommandBufferFailed("submit command buffer"),
            DlssError::DataPathFailed("permission denied".to_string()),
        ];
        for error in &errors {
            let text = error.to_string();
            assert!(!text.is_empty(), "{error:?} has an empty message");
            assert!(
                text.contains("DLSS failed") || text.contains("DLSS is not active"),
                "{error:?} must name the failure: {text}"
            );
            assert!(
                text.contains("Frame generation is off"),
                "{error:?} must state the fallback: {text}"
            );
        }
        // The load-error conversion keeps the step straight.
        assert_eq!(
            DlssError::from(DlssLoadError::NotFound),
            DlssError::CoreNotFound
        );
        assert_eq!(
            DlssError::from(DlssLoadError::MissingSymbol("X")),
            DlssError::MissingCoreSymbol("X")
        );
    }

    #[test]
    fn feature_requirement_reasons_decode_the_bits() {
        let supported = NgxFeatureRequirement {
            feature_supported: 0,
            min_hw_architecture: 0,
            min_os_version: [0; 255],
        };
        assert!(supported.unsupported_reasons().is_empty());
        let driver = NgxFeatureRequirement {
            feature_supported: 2,
            min_hw_architecture: 0,
            min_os_version: [0; 255],
        };
        assert!(
            driver.unsupported_reasons().join(" ").contains("driver"),
            "{:?}",
            driver.unsupported_reasons()
        );
        let adapter = NgxFeatureRequirement {
            feature_supported: 4,
            min_hw_architecture: 0,
            min_os_version: [0; 255],
        };
        assert!(
            adapter.unsupported_reasons().join(" ").contains("RTX"),
            "{:?}",
            adapter.unsupported_reasons()
        );
    }

    #[test]
    fn frame_inputs_validate_the_happy_path() {
        valid_inputs().validate().expect("valid inputs must pass");
        // HUD-less and the real output are optional.
        let mut inputs = valid_inputs();
        inputs.hud_less = None;
        inputs.validate().expect("missing HUD-less must still pass");
        let mut inputs = valid_inputs();
        inputs.output_real = Some(test_image(1920, 1080, true));
        inputs.validate().expect("optional real output must pass");
        // First frame after activation (reset) is fine.
        let mut inputs = valid_inputs();
        inputs.reset = true;
        inputs.validate().expect("reset must pass");
    }

    #[test]
    fn frame_inputs_reject_a_null_handle() {
        let mut inputs = valid_inputs();
        inputs.motion_vectors.image = std::ptr::null_mut();
        let err = inputs.validate().unwrap_err();
        assert!(err.contains("motion-vector"), "{err}");
        let mut inputs = valid_inputs();
        inputs.depth.image_view = std::ptr::null_mut();
        assert!(inputs.validate().unwrap_err().contains("depth"));
    }

    #[test]
    fn frame_inputs_reject_dimension_mismatch() {
        let mut inputs = valid_inputs();
        inputs.depth = test_image(1280, 720, false);
        let err = inputs.validate().unwrap_err();
        assert!(err.contains("depth") && err.contains("dimensions"), "{err}");
        let mut inputs = valid_inputs();
        inputs.width = 0;
        assert!(inputs.validate().is_err());
    }

    #[test]
    fn frame_inputs_reject_an_unwritable_output() {
        let mut inputs = valid_inputs();
        inputs.output_interpolated.read_write = false;
        let err = inputs.validate().unwrap_err();
        assert!(err.contains("writable"), "{err}");
        let mut inputs = valid_inputs();
        // B8G8R8A8_SRGB (50): a valid format that differs
        // from the colour format (43), so validation must reject
        // the mismatch. (44 is B8G8R8A8_UNORM, not R8G8B8A8_UNORM.)
        inputs.output_interpolated.format = 50;
        let err = inputs.validate().unwrap_err();
        assert!(err.contains("format"), "{err}");
    }

    #[test]
    fn frame_inputs_reject_bad_scalars() {
        let mut inputs = valid_inputs();
        inputs.jitter_x = f32::NAN;
        assert!(inputs.validate().unwrap_err().contains("jitter"));
        let mut inputs = valid_inputs();
        inputs.frame_time_seconds = 0.0;
        assert!(inputs.validate().unwrap_err().contains("frame time"));
        let mut inputs = valid_inputs();
        inputs.frame_time_seconds = f32::INFINITY;
        assert!(inputs.validate().is_err());
        let mut inputs = valid_inputs();
        inputs.mvec_scale_x = 0.0;
        assert!(inputs.validate().unwrap_err().contains("motion-vector"));
        let mut inputs = valid_inputs();
        inputs.camera_view_to_clip = Some([f32::NAN; 16]);
        assert!(inputs.validate().unwrap_err().contains("camera_view_to_clip"));
        let mut inputs = valid_inputs();
        inputs.camera_near = Some(-1.0);
        assert!(inputs.validate().unwrap_err().contains("camera_near"));
    }

    #[test]
    fn ngx_image_resource_builds_the_vulkan_struct() {
        let image = test_image(640, 480, true);
        let resource = image.to_ngx_resource();
        assert_eq!(resource.resource_type, 0);
        assert!(resource.read_write);
        assert_eq!(resource.image_view_info.format, 43);
        assert_eq!(resource.image_view_info.width, 640);
        assert_eq!(resource.image_view_info.height, 480);
        assert_eq!(
            resource.image_view_info.subresource_range.aspect_mask, 0x1,
            "colour aspect for colour images"
        );
        let depth = image.to_ngx_resource_depth();
        assert_eq!(
            depth.image_view_info.subresource_range.aspect_mask, 0x2,
            "depth aspect for the depth image"
        );
        let bad = NgxImageResource {
            image: std::ptr::null_mut(),
            image_view: 0x2000 as *mut core::ffi::c_void,
            format: 43,
            width: 640,
            height: 480,
            read_write: false,
        };
        assert!(!bad.is_valid());
        let bad_format = NgxImageResource {
            format: 0,
            ..test_image(640, 480, false)
        };
        assert!(!bad_format.is_valid());
    }

    #[test]
    fn session_is_send() {
        // The renderer holds the session behind a Mutex on an
        // Arc'd renderer; Send is the bound that matters.
        fn assert_send<T: Send>() {}
        assert_send::<DlssSession>();
    }
}
