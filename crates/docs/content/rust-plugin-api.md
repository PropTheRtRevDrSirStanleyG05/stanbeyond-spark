# Rust Plugin API — Native .DLL / .so Mods

Native mods are trusted code: a Windows `.DLL` or a Linux `.so`
that the engine loads when the user explicitly enables the mod.
There is NO macOS target and no `.dylib` — never ship one, never
document one.

This page is written from the real skeleton at
`docs/examples/dll-plugin-skeleton/` (read it there; this page
paraphrases it, the skeleton is the authority) and from
`crates/engine-core/src/mods.rs` (the manifest and registry the
engine actually validates against). If this page and either of
those disagree, the code wins.

## The C ABI entry point — stanbeyond_register

The engine loads the library and calls ONE stable C ABI entry
point. That function registers components, systems, and dispatch
handlers through the function pointers the engine hands it. The
skeleton only proves the ABI shape compiles — the real registration
API is defined by the engine's plugin header for v0.1.

```rust
#[no_mangle]
pub extern "C" fn stanbeyond_register(api_version: u32) -> i32 {
    if api_version != 1 {
        return -1;
    }
    // Register components / systems / dispatch handlers here.
    0
}
```

Rules, from the skeleton:

- Return `0` on success, non-zero on failure.
- `api_version` is the engine's plugin ABI version (currently
  `1`). Return non-zero if the plugin does not support it.
- The plugin also exports a human-readable name for the editor's
  mod list:

```rust
#[no_mangle]
pub extern "C" fn stanbeyond_plugin_name() -> *const c_char {
    c"Example DLL Plugin".as_ptr() as *const c_char
}
```

## Building the skeleton

Build with `cargo build --release`. The output is
`libexample_dll_plugin.so` (Linux) or `example_dll_plugin.dll`
(Windows). The skeleton crate is a `cdylib`:

```toml
[lib]
crate-type = ["cdylib"]
```

## The manifest — manifest.json

Every native mod ships a manifest JSON alongside the library, in a
folder under `mods/`. The engine validates it with
`engine_core::mods::ModManifest::validate` before the mod can run.
This is the skeleton's own manifest, verbatim:

```json
{"description":"Skeleton native plugin. Rename the library per platform: .dll on Windows, .so on Linux. No macOS target.","engine_version":"0.1.0","entry_point":"stanbeyond_register","kind":"mod","library":"example_dll_plugin.dll","name":"Example DLL Plugin","permissions":[],"source":"native","version":"0.1.0"}
```

Manifest fields (`ModManifest` in `crates/engine-core/src/mods.rs`):

- `name`, `version` — non-empty, or validation fails.
- `engine_version` — major.minor must match the engine
  (`ENGINE_VERSION`, currently `"0.1.0"`); patch differences are
  fine, `0.2.0` is rejected. Checked by
  `engine_version_compatible`.
- `kind` — `"mod"`, `"addon"`, or `"script"`.
- `source` — `"native"` for a DLL/.so mod. (Other sources:
  `"json"`, `"wasm"`, `"lua"`, `"basic"` — see the modding guide.)
- `entry_point` — required for native mods, e.g.
  `"stanbeyond_register"`. A native mod without one fails
  validation.
- `library` — required for native mods, e.g. `"my_mod.dll"` on
  Windows / `"my_mod.so"` on Linux.
- `permissions` — what the mod requests, e.g.
  `["filesystem.read", "network"]`. JSON/script mods must request
  none beyond the sandbox default.
- `description` — free text.
- `enabled` — default `true`, BUT native mods are never
  auto-enabled: `ModManifest::requires_opt_in` is true for native
  mods, so an enabled native entry always means the user explicitly
  opted in.

## Trust and enablement — read this before shipping a DLL mod

Native plugins are trusted code. They only ever run after the user
explicitly enables the mod, and the editor shows a trusted-code
warning on first enable. That is the whole security model for
native mods in v0.1: there is no sandbox around a DLL/.so. If your
mod can be a `.wasm`, `.lua`, or `.json` mod instead, ship that —
sandboxed mods need no trust warning and no opt-in. See the
modding guide for the trade-off.

## The registry — what the engine does with your manifest

`ModRegistry` (in `mods.rs`) holds one `ModEntry` per detected mod
(manifest + which folder found it + its path). `enabled()` returns
the enabled entries; `enabled_native()` returns the enabled native
ones; `set_enabled(name, enabled)` flips one. The editor renders
the registry with enable/disable checkboxes; the watcher rescans
`mods/` / `addons/` / `scripts/` on startup and live.

## What the v0.1 Rust check proves — and what it does not

The docs test harness checks the Rust examples on this page by
name, not by compilation: a test asserts that each named item
(`stanbeyond_register`, `stanbeyond_plugin_name`,
`ModManifest`, `ModSource`, `ModRegistry`,
`engine_version_compatible`, `JsonMod`, `ModPack`,
`install_pack`) actually exists in the referenced source file
(the skeleton's `src/lib.rs` or `crates/engine-core/src/mods.rs`).
That catches a doc naming a function the engine removed. It is NOT
a compile check: it does not prove the snippet builds, and it does
not prove the plugin header's registration API (which the skeleton
itself says is defined elsewhere for v0.1). Do not read more into
it than that.
