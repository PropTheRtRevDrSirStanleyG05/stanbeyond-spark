# Packaging — STANBEYOND Spark v0.1

Release targets (no macOS — no Mac builds, no `.dylib`, no Mac testing):

| Target | Artifact | Tooling |
| --- | --- | --- |
| Windows | `.EXE` (engine + exported games) | cargo-xwin (present in this VM) |
| Linux | `.deb` | cargo-deb / dpkg |
| Linux | AppImage | appimagetool |
| Android | `.APK` (engine itself + exported games) | cargo-apk / cargo-ndk |
| Web | HTML (WASM game export) | wasm-pack / cargo build --target wasm32-unknown-unknown |
| WebAssembly 64-bit | raw headless engine module (not a browser export) | `packaging/wasm64.sh` |

## wasm64 — experimental headless target

Run `./packaging/wasm64.sh` to build the engine library for
`wasm64-unknown-unknown`. Rust currently has no prebuilt standard-library
component for this target, so the script requires `rust-src` and builds the
standard library with Cargo's `build-std` path. The resulting module uses a
64-bit WebAssembly target, but this does **not** make it a browser/JavaScript
Memory64 export: the existing wasm-bindgen HTML bridge and
`packaging/html-wasm.sh` remain wasm32-only and unchanged.

This target is the headless engine configuration (`--no-default-features`),
not the desktop GPUI application. BYOK HTTP calls and native fTetWild process
launching are unavailable on wasm64; the BYOK API returns an explicit
unavailable error. This is a compile/build path, not a claim of runtime
compatibility with current browsers or hosts.

The raw module exports `stanbeyond_mem64_abi_version`,
`stanbeyond_mem64_pointer_bits`, `stanbeyond_mem64_alloc`,
`stanbeyond_mem64_free`, and `stanbeyond_mem64_step_scene_json`. The last
function accepts a serialized `engine_core::Scene` and fixed-tick count,
steps the engine's real physics session, then returns serialized scene JSON
in a module-owned buffer. Pointer parameters and buffer lengths use wasm64
pointer/`usize` width; returned buffers must be freed with the matching
pointer and exact length. The ABI docs in `app/src/wasm64.rs` define safety
requirements and status codes.

## UI split by platform (binding)

- **Desktop** (Windows `.EXE`, Linux `.deb`/AppImage): **GPUI editor**.
  GPUI shell for panels, inspector, object list, scene view, event
  sheet, GLB tab.
- **Android** (`.APK`, engine itself running on Android): **FULL WGPU UI**.
  No GPUI on Android — GPUI does not target Android, do not force it.
  The Android UI is wgpu-based (same dropdown/checkbox scripting, same
  project format, same touch-friendly layout, same MCP/BYOK/GLB features
  where feasible), sharing the engine-core / physics / renderer /
  scripting crates with desktop.
- The **renderer is wgpu on ALL platforms**; only the editor UI layer
  differs. Platform gating must keep the two UI layers cleanly
  separated: desktop never pulls the Android UI in, Android never pulls
  GPUI in.

## Android in v0.1 — honest scope

Runs on Android in v0.1: project load/save (same GDevelop-compatible
JSON), scene editing via dropdowns/checkboxes, 2D+3D play with physics,
GLB tab library search, Lua/Basic + WASM mods.

Desktop-only for now: native DLL/.so mods (Android uses WASM/Lua mods
instead), GPUI editor shell (Android uses the wgpu UI instead), HTML
export packaging (done on desktop).

## Scripts (v0.1)

- `packaging/windows-exe.sh` — cargo-xwin build for `x86_64-pc-windows-msvc`
- `packaging/debian.sh` — cargo-deb build (manual dpkg-deb fallback)
- `packaging/appimage.sh` — AppImage build via appimagetool
- `packaging/android-apk.sh` — cargo-apk build for `aarch64-linux-android`
- `packaging/html-wasm.sh` — WASM game export build
- `packaging/wasm64.sh` — experimental raw wasm64 headless engine build
- `packaging/common.sh` — shared helpers (preset resolution, artifact reporting)
- `packaging/preset_json` — see `crates/build-presets/examples/preset_json.rs`:
  the scripts resolve the preset through the build-presets crate and
  write `preset.json` next to the export config; values are never
  hard-coded in the scripts.

Each script was attempted in this VM; see
`packaging/PACKAGING-STATUS.md` for the honest per-target outcome
(built / failed + exact error + what real Windows/Android hardware is
needed to finish). No faked artifacts.
