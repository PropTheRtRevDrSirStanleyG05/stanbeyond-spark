# Packaging — STANBEYOND Spark v0.1

Release targets (no macOS — no Mac builds, no `.dylib`, no Mac testing):

| Target | Artifact | Tooling |
| --- | --- | --- |
| Windows | `.EXE` (engine + exported games) | cargo-xwin (present in this VM) |
| Linux | `.deb` | cargo-deb / dpkg |
| Linux | AppImage | appimagetool |
| Android | `.APK` (engine itself + exported games) | cargo-apk / cargo-ndk |
| Web | HTML (WASM game export) | wasm-pack / cargo build --target wasm32-unknown-unknown |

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
- `packaging/common.sh` — shared helpers (preset resolution, artifact reporting)
- `packaging/preset_json` — see `crates/build-presets/examples/preset_json.rs`:
  the scripts resolve the preset through the build-presets crate and
  write `preset.json` next to the export config; values are never
  hard-coded in the scripts.

Each script was attempted in this VM; see
`packaging/PACKAGING-STATUS.md` for the honest per-target outcome
(built / failed + exact error + what real Windows/Android hardware is
needed to finish). No faked artifacts.
