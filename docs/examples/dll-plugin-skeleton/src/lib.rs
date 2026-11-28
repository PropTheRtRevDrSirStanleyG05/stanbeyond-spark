//! Example native plugin skeleton for STANBEYOND Spark.
//!
//! Build with `cargo build --release`. The output is
//! `libexample_dll_plugin.so` (Linux) or `example_dll_plugin.dll`
//! (Windows). No macOS target.
//! (see the manifest next to this file) inside a folder in `mods/`.
//!
//! The engine loads the library and calls ONE stable C ABI entry point:
//! `stanbeyond_register`. That function registers components, systems
//! and dispatch handlers through the function pointers the engine hands
//! it. This file only proves the ABI shape compiles — the real
//! registration API is defined by the engine's plugin header for v0.1.
//!
//! SECURITY: native plugins are trusted code. They only ever run after
//! the user explicitly enables the mod, and the editor shows a
//! trusted-code warning on first enable.

use std::os::raw::c_char;

/// Called once by the engine when the mod is enabled.
/// Return 0 on success, non-zero on failure.
/// `api_version` is the engine's plugin ABI version; return non-zero
/// if the plugin does not support it.
#[no_mangle]
pub extern "C" fn stanbeyond_register(api_version: u32) -> i32 {
    if api_version != 1 {
        return -1;
    }
    // Register components / systems / dispatch handlers here.
    0
}

/// Human-readable plugin name, for the editor's mod list.
#[no_mangle]
pub extern "C" fn stanbeyond_plugin_name() -> *const c_char {
    c"Example DLL Plugin".as_ptr() as *const c_char
}
