# Packaging status — STANBEYOND Spark v0.1

Checkpoint: 2026-11-28 (VM run — SHIP BUILD, all 57 items). Scripts in `packaging/`, artifacts in
`packaging/dist/<target>/`, build logs in `packaging/logs/`.
Nothing here has been published, released, or uploaded anywhere.

Renderer policy (binding): wgpu prefers the Vulkan backend wherever one
is available; DirectX 12 is a run-time fallback on Windows only. The
Linux/AppImage/.deb builds ship no DX12 path; the Android APK uses
Vulkan first with a GLES fallback where the device has no Vulkan.

Preset seam: every script resolves the build preset through the
`build-presets` crate (`crates/build-presets/examples/preset_json.rs`)
and writes it as `preset.json` next to the export config before
building. Preset values are never hard-coded in the scripts.

## Results — SHIP BUILD 2026-11-28 (rebuilt from the full 57-item tree)

| Target | Result | Artifact | Size | SHA-256 |
| --- | --- | --- | --- | --- |
| Windows .EXE (release) | **BUILT** — real fxc/Wine route (see below) | `packaging/dist/windows/stanbeyond-engine.exe` | 46,489,088 B | `17ea5094…f9f5c11` |
| Windows .EXE (debug) | superseded by release | — | — | — |
| Linux .deb (release) | **BUILT + VERIFIED RUNNABLE** | `packaging/dist/debian/stanbeyond-spark_0.1.0_amd64.deb` | 13,288,612 B | `bc5c1149…6972803` |
| Linux AppImage (release) | **BUILT + VERIFIED RUNNABLE** | `packaging/dist/appimage/STANBEYOND-Spark-0.1.0-x86_64.AppImage` | 19,884,536 B | `6424b3de…54023f` |
| Android .APK (debug) | **BUILT, signed, entry point present, surface-present path in — NOT launch-tested** | `packaging/dist/android/stanbeyond-spark-debug.apk` | 548,434,289 B | `46dd0984…de4bc15d` |
| HTML / WASM | **BUILT** | `packaging/dist/html/pkg/stanbeyond_game_bg.wasm` | 3,466,120 B | `bff9eae3…ce7a8abb` |

Full hashes (from `sha256sum`, ship build 2026-11-28):

- `stanbeyond-engine.exe` (release): `17ea5094ecdcfa5dbb2d142af19af861458c1acbd71b0f839bff23f87f9f5c11`
- `stanbeyond-spark_0.1.0_amd64.deb`: `bc5c11499fdd6fd0484ed8a4eeef9ea210cce5c7e7efdf3bab27e8e3d6972803`
- `STANBEYOND-Spark-0.1.0-x86_64.AppImage`: `6424b3de8f48b3d2fbb5574298ca5efe42f5e0e1b86a489affb0e487a754023f`
- `stanbeyond-spark-debug.apk`: `46dd0984ff6ae0698d60f94b3d4b6edd46dabbdd95d9814a1ffe3c54de4bc15d`
- `stanbeyond_game_bg.wasm`: `bff9eae3d5b7ff1305961cc9e91a6ed3c4bdbc39c7f55e2388fb17f3ce7a8abb`

Previous (v0.1-round) artifacts, superseded — they predate the last 6 items:

| Target | Old size / SHA-256 prefix |
| --- | --- |
| Windows .EXE (debug) | 92,636,160 B, `7e7292c7…2bb323` |
| Linux .deb (release) | 13,102,264 B, `4a736b66…cac6b8` |
| Linux AppImage (release) | 19,839,480 B, `0b9ee885…64ecf0` |
| Android .APK (debug) | 512,561,521 B, `c522fc2f…412759` |
| HTML / WASM | 3,461,046 B, `6500a53e…b8d6325` |

## Results — v0.1 round (superseded, kept for history)

| Target | Result | Artifact | Size | SHA-256 |
| --- | --- | --- | --- | --- |
| Windows .EXE (debug) | **BUILT** | `packaging/dist/windows/stanbeyond-engine.exe` | 92,636,160 B | `7e7292c7…2bb323` |
| Windows .EXE (release) | **FAILED** — needs real `fxc.exe` | — | — | — |
| Linux .deb (release) | **BUILT** | `packaging/dist/debian/stanbeyond-spark_0.1.0_amd64.deb` | 13,102,264 B | `4a736b66…cac6b8` |
| Linux AppImage (release) | **BUILT** | `packaging/dist/appimage/STANBEYOND-Spark-0.1.0-x86_64.AppImage` | 19,839,480 B | `0b9ee885…64ecf0` |
| Android .APK (debug) | **BUILT, signed, entry point present, surface-present path in — NOT launch-tested** | `packaging/dist/android/stanbeyond-spark-debug.apk` | 512,561,521 B | `c522fc2f…412759` |
| HTML / WASM | **BUILT** | `packaging/dist/html/pkg/stanbeyond_game_bg.wasm` | 3,461,046 B | `6500a53e…b8d6325` |

Full hashes (from `sha256sum`):

- `stanbeyond-engine.exe`: `7e7292c7c6242b7d43ae46ea1de531236aa5f8a0396f31e403d8397d7a2bb323`
- `stanbeyond-spark_0.1.0_amd64.deb`: `4a736b66df31ac237cde5a7202200e18cff26b6b04e7a75b7b4b0ecd24cac6b8`
- `STANBEYOND-Spark-0.1.0-x86_64.AppImage`: `0b9ee885d896f13eeb8ba60b632a263aa005635079f4b0ac6b6057374464ecf0`
- `stanbeyond-spark-debug.apk`: `c522fc2fbbfb6d9d7bf6db66be6226c8134e99cd577d865fd31f676f82412759` (rebuilt 2026-11-28 with the surface-present path, final source; supersedes `5c6543dc…04ffce` — same code, formatting-only source change between the two builds — and `ef4d1926…e38cea`)
- `stanbeyond_game_bg.wasm`: `6500a53e5dd92aaf36ff4b7a0506894fe50587e7db1a70f2fefd84bebb8d6325`

## Ship build 2026-11-28 — what changed vs the v0.1 round

### Windows release .EXE — BUILT (was FAILED)

The `fxc.exe` block was closed in this VM, in three steps:

1. **Real fxc.exe, not dxc.** The June 2010 DirectX SDK
   (`DXSDK_Jun10.exe`, Microsoft download, 599 MB) was extracted
   with 7z; `Utilities/bin/x64/fxc.exe` (PE32+, 64-bit) +
   `D3DCompiler_43.dll` (from `Redist/Jun2010_D3DCompiler_43_x64.cab`)
   staged at `~/workspace/spark-ship-tmp/fxc/` (outside the repo —
   Microsoft binaries are never shipped in the tree). The wrapper
   `fxc/fxc-wine.sh` runs it under Wine 9 (wine64) and converts the
   two path arguments with `winepath -w`. Proven standalone first:
   vs_4_1 + ps_4_1 compiled to real DXBC headers. `GPUI_FXC_PATH`
   points at the wrapper (gpui's build.rs honours that env var).
   The NuGet `Microsoft.Windows.SDK.CPP.x64` / `BuildTools`
   packages were checked first — neither contains fxc.exe. The
   Windows SDK installer (`winsdksetup.exe`) was also tried and
   rejected: it is 32-bit and this VM has no wine32 (i386
   multiarch install breaks on held libpam/libsystemd packages).
   Disk cost of the route: ~1.2 GB extracted DXSDK + 599 MB
   installer, kept in `~/workspace/spark-ship-tmp/` (delete the
   `dxsdk/` extraction to reclaim 1.2 GB; keep `fxc/` — the
   wrapper + 2 binaries are what a rebuild needs).
2. **clang-18 toolchain restored.** The release build failed on
   `ittapi-sys`: cc-rs could not find `clang-cl` — clang 18 had
   vanished from this VM since the v0.1 round (same class of loss
   as libxkbcommon). Reinstalled `clang-18 lld-18 llvm-18` via
   apt; Ubuntu's clang package ships no `clang-cl` binary, so
   `/usr/lib/llvm-18/bin/clang-cl` is a symlink to `clang`
   (clang switches to MSVC driver mode by argv[0]; verified:
   `--version` reports `Target: x86_64-pc-windows-msvc`).
   Re-create the symlink if the VM resets.
3. **gpui cross-compile bug, fixed by vendoring.** With clang +
   fxc in place the build failed again: gpui's lib expects
   `OUT_DIR/shaders_bytes.rs` in release, but gpui 0.2.2's
   build.rs gates its whole `windows` module on the HOST OS
   (`#[cfg(target_os = "windows")]`), so cross-compiling from
   Linux never runs `compile_shaders()` at all. Fix: gpui 0.2.2
   vendored at `vendor/gpui/` (`[patch.crates-io]`, same precedent
   as `vendor/xattr`) with a minimal build.rs change — the HLSL
   precompilation lives in an always-compiled `windows_shaders`
   module that runs whenever the TARGET is Windows; the .rc
   embedding stays host-gated and is skipped on cross-builds
   (the .EXE links and runs without it, same as the debug
   cross-build). Verified: `shaders_bytes.rs` generated in the
   gpui OUT_DIR, and the shipped .EXE contains exactly 16 `DXBC`
   blobs (8 modules × vs/ps) — genuine fxc output, not dxc DXIL.
   The release .EXE is 46,489,088 B (debug was 92,636,160 B).
   It has never been RUN — no Windows machine here; that is
   still Stanley's real-Windows check.

### Linux .deb — rebuilt, verified runnable

- Release binary rebuilt from the full tree (53,258,856 B, was
  53,151,160 B). cargo-deb warned about missing copyright info
  (the `authors` field was removed in the v0.1 cleanup) but
  produced the .deb anyway, same as the v0.1 round. Verified:
  `dpkg-deb --info/--contents` clean; extracted binary runs
  `--help` under xvfb, exit 0, prints
  `stanbeyond-engine 0.1.0 — STANBEYOND Spark`.

### Android .APK — rebuilt, signed, verified

- Rebuilt from the full tree: 548,434,289 B (was 512,561,521 B —
  the last-6-items code is in). Signed via the `--out` fallback
  (cargo-apk in-place sign still fails on this volume).
  Verified by hand: `apksigner verify` v1+v2+v3 true, 1 signer;
  `.so` exports `ANativeActivity_onCreate` + `android_main`;
  manifest `com.stanbeyond.engine`, minSdk 21, targetSdk 34,
  `android.app.NativeActivity`. Launch still untested — no
  device/emulator in VM; needs Stanley's phone.

### HTML / WASM — rebuilt after a vr-xr fix

- The first ship rebuild failed: `openxr-sys 0.11.0` does not
  build for wasm32 (`libc::timespec` / `wchar_t` do not exist
  there) — VR landed after the v0.1 wasm build, so this was the
  first wasm build to pull it in. Fix (same pattern as the
  wasmtime/mlua/ufbx wasm gatings): the `openxr` dep in
  `crates/vr-xr/Cargo.toml` is now native-only
  (`[target.'cfg(not(target_arch = "wasm32"))'.dependencies]`),
  and the `#[cfg(feature = "openxr")]` gates in
  `openxr_backend.rs` also exclude wasm32 (a cargo feature is
  target-independent, so the feature alone does not gate the
  dep out); the feature-off path (`make_backend` →
  `OpenXrFeatureDisabled`, mock covers tests) serves wasm32,
  and the real-only imports moved inside `mod real` to keep
  the crate warning-free on wasm32. `cargo check -p vr-xr`
  passes on wasm32 and native. Rebuilt wasm: 3,466,120 B,
  valid MVP module, `WebGame` exports present. Browser load
  still untested; `render_frame` still clears only.

### Environment notes added this run

- `target/` pruned before the rebuilds (126 GB → 33 GB) by
  keeping the 2 newest build-script hash dirs per crate and
  deleting `debug/incremental` + `debug/apk` — cargo re-runs
  build scripts as needed; no source touched. Disk free went
  49 GB → 72 GB before the builds.
- `wine 9` is installed in this VM (wine64 works; wine32 does
  NOT — i386 multiarch breaks on held packages, so 32-bit
  Windows binaries cannot run here).
- `p7zip-full` installed (apt) for the DXSDK extraction.
- A runtime restart interrupted the first Windows release
  attempt mid-compile (no artifact — the stale debug .EXE had
  been deleted first, so nothing stale could pass as fresh);
  the re-run resumed from cargo's cache.

## Per-target detail — v0.1 round (history; current state is in "Ship build 2026-11-28" above)

### Windows .EXE — debug BUILT, release FAILED (v0.1 round; release BUILT in the ship build — see above)

- Debug: `cargo xwin build -p stanbeyond-engine --target
  x86_64-pc-windows-msvc` (debug profile), exit 0. Verified with
  `file`: `PE32+ executable (console) x86-64, for MS Windows, 7
  sections`. Not run: Wine is not installed in this VM and there is
  no Windows machine here — needs a run on real Windows.
  The debug build is genuinely runnable on real Windows: gpui
  compiles its HLSL shaders at run time there via
  `D3DCompileFromFile`.
- Release: blocked twice, both fixed in turn except the last one:
  1. `ring 0.17.14` build script failed with `cc-rs: failed to find
     tool "llvm-lib"`. Fixed by installing system LLVM
     (`sudo apt-get install llvm`, Apache-licensed toolchain only)
     and adding its `bin/` to `PATH` in `windows-exe.sh`.
  2. `gpui 0.2.2` release build panics with `Failed to find
     fxc.exe` — its build script precompiles HLSL shaders with
     `fxc.exe` (`#[cfg(not(debug_assertions))]`), which ships only
     with the Windows 10 SDK. There is no Linux `fxc`.
     The DirectXShaderCompiler (`dxc`, Linux build) was downloaded
     and tested as a stand-in and **rejected**: `dxc` emits DXIL
     (SM 6.0) while gpui's renderer is D3D11, which only accepts
     DXBC — a dxc-built release .EXE would link but fail to create
     shaders at run time on Windows. The download was removed again.
  - `windows-exe.sh` now fails fast for release without `fxc.exe`
    and points at `--debug`. A real release .EXE needs a Windows
    machine / Windows CI runner with the Windows 10 SDK.

### Linux .deb — BUILT (via cargo-deb 3.8.0)

- `packaging/debian.sh` → `cargo deb --manifest-path app/Cargo.toml
  --profile release --output packaging/dist/debian/stanbeyond-spark_0.1.0_amd64.deb`.
  Package name inside is `stanbeyond-engine` 0.1.0-1, amd64,
  Depends: `libc6, libxcb1, libxkbcommon-x11-0, libxkbcommon0`.
  Contents: `/usr/bin/stanbeyond-engine` (53,151,160 B release
  binary) + copyright file.
- Verified: `dpkg-deb --info` / `--contents` clean, and the release
  binary runs `--help` under `xvfb-run -a` with exit 0.
- Mid-build failure, fixed: the release link failed with
  `rust-lld: error: unable to find library -lxkbcommon-x11` because
  `libxkbcommon-x11-dev` was not installed in this VM image (it had
  been reinstalled on 2026-11-28 on a previous image). Fixed with
  `sudo apt-get update && sudo apt-get install -y
  libxkbcommon-x11-dev mesa-vulkan-drivers`; the link then passed.
  (The `apt-get update` itself took ~12 min at ~100 kB/s on the
  Ubuntu mirror; later installs were fast.)
- A runtime restart killed the first .deb run mid-compile (log
  `packaging/logs/debian.log` ends at `nalgebra`); the re-run
  resumed from cargo's cache and finished.

### Linux AppImage — BUILT (appimagetool, extracted)

- `packaging/appimage.sh` reuses the release binary, assembles an
  AppDir (binary + MIT LICENSE + `preset.json` + desktop entry +
  generated 256×256 placeholder icon — no real engine icon ships
  yet), and packs it with appimagetool (continuous build 370,
  2026-11-06).
- Verified: runs `--help` under `xvfb-run -a` with
  `APPIMAGE_EXTRACT_AND_RUN=1`, exit 0.
- Two VM quirks, both fixed in the script: (1) no FUSE in this VM,
  so the appimagetool AppImage itself cannot mount — it is
  extracted once with `--appimage-extract` and the extracted binary
  is run; (2) this VM's umask 0007 leaves AppDir files at 0660 and
  appimagetool refuses to pack those — the script now runs
  `chmod -R a+rX` on the AppDir first.

### Android .APK — BUILT, signed, entry point present, NOT launch-tested

- `packaging/android-apk.sh` → `cargo apk build -p stanbeyond-engine
  --lib --target aarch64-linux-android --no-default-features
  --features android-ui` (debug). Exit 0 (via the sign fallback
  below). `apksigner verify`: **Verifies**, v1 + v2 + v3 schemes
  true, 1 signer (auto-generated debug keystore at
  `~/.android/debug.keystore` — standard Android debug keystore
  location, outside the repo; no keystore was added to the
  workspace). Contents: `AndroidManifest.xml` (package
  `com.stanbeyond.engine`, activity `android.app.NativeActivity`,
  exported, MAIN/LAUNCHER, `android.app.lib_name` =
  `stanbeyond_engine`, minSdk 21 / targetSdk 34) +
  `lib/arm64-v8a/libstanbeyond_engine.so` (512,535,384 B, debug,
  unstripped — hence the ~489 MB APK).
- **Entry point FIXED 2026-11-28** (was the launch-crash blocker):
  the `.so` now exports `ANativeActivity_onCreate` (from the
  `android-activity` 0.6.1 glue, MIT OR Apache-2.0) and
  `android_main` (verified with `llvm-nm -D` on the `.so` extracted
  from the delivered APK). `app/src/android.rs` (Android-only) runs
  the `android_main` loop: one `EditorState` (example scene) + one
  `AndroidUiState`, lifecycle/input polling, touch-down taps
  dispatched into `editor::android_ui::handle_tap`, and one frame
  rendered through the real wgpu pipeline and **presented** to the
  `ANativeWindow` surface on window/redraw/resize/input
  (`editor::android_ui::present_android_frame` →
  `renderer::render_presented`). New dep (Android-only, never built
  on desktop): `android-activity 0.6` with feature
  `native-activity`; app feature `android-ui` forwards to
  `editor/android-ui`. The phone-test activity mismatch is fixed
  too: `phone_test::DEFAULT_ACTIVITY` is now
  `android.app.NativeActivity` (was the non-existent
  `com.stanbeyond.engine.MainActivity`), and
  `packaging/phone-test.sh` defaults to it.
- **Surface-present path ADDED 2026-11-28** (was the blank-window
  gap): `renderer::Presenter` (`Renderer::create_presenter` /
  `resize_presenter` / `render_presented`) creates a wgpu surface
  from raw window/display handles, configures it, and presents
  each rendered frame (present count tracked; `Outdated`/`Lost`
  reconfigure-and-retry once, timeout/occluded skips the frame).
  `android_main` owns the `Presenter`: created when the window
  appears, reconfigured on resize, dropped immediately on
  `TerminateWindow` / window loss, recreated for the next window;
  a failed present drops it so the next frame recreates it. The
  scene is encoded once and shared by the headless readback path
  and the surface path (a surface whose format is not
  `Rgba8UnormSrgb` gets its own pipeline set, built lazily). New
  dep: `raw-window-handle 0.6` (MIT OR Apache-2.0 OR Zlib) in the
  renderer (platform-generic) and Android-gated in the app. Proven
  end-to-end on a real X11 window under Xvfb (renderer tests:
  real present, resize reconfigures, exactly one present per
  rendered frame; surface format was `Bgra8UnormSrgb`, so the
  alternate-format pipeline path was exercised). The APK was
  rebuilt with this path (`c522fc2f…412759`, 512,561,521 B).
- **Honest limit — launch still untested**: the present path is
  implemented and compile-checked for Android, and proven on a
  real X11 window under Xvfb — but no Android device or emulator
  exists in this VM, so the APK itself has never launched.
  Stanley's phone is the test. Also not yet persisted on Android:
  `SaveState` is a no-op and the app always starts from the
  example scene.
- Install/launch still needs a real device: `adb` ships in the SDK
  at `$ANDROID_HOME/platform-tools/adb` but is not on `PATH` in
  this VM; `packaging/phone-test.sh` does that step on Stanley's
  phone. **Not launch-tested anywhere** — no device or emulator in
  this VM.
- Fixes made along the way (all in the script / manifest config):
  - cargo-apk needs `ANDROID_HOME` (SDK root) — added.
  - cargo-apk defaults to platform 30, which is not installed
    (only android-34/36 are); the target SDK is set to 34 via
    `[package.metadata.android.sdk]` in `app/Cargo.toml` —
    cargo-apk reads the manifest from TOML, not from a
    hand-written `AndroidManifest.xml`.
  - The app lib needs `crate-type = ["cdylib", "rlib"]` (added to
    `app/Cargo.toml`) or cargo-apk finds no `.so` to pack.
  - Debug signing needs Java: installed
    `openjdk-21-jre-headless` (provides `keytool` + `java` for
    `apksigner`); the script sets `JAVA_HOME` when it finds it.
  - Without `--lib`, cargo-apk 0.10.0 builds the `[[bin]]` too and
    panics with `Bin is not compatible with Cdylib` *after* the APK
    is already signed; `--lib` avoids that.
  - `crates/phone-test/src/lib.rs`: added
    `target/debug/apk/stanbeyond_engine.apk` (underscore — the lib
    name) to the APK candidates, since cargo-apk names the file
    after the lib, not the bin.
  - **In-place signing fails on this VM's btrfs volume**:
    cargo-apk's `apksigner sign` (in place) dies with
    `java.io.IOException: No space left on device` even with 60 GB
    free — while a plain 600 MB `dd` write in the same directory
    succeeds and `apksigner sign --out <fresh file>` succeeds.
    `android-apk.sh` now tolerates cargo-apk's non-zero exit when
    the aligned APK was still produced (stale APKs are deleted
    before the build so a stale file can never pass as fresh) and
    signs via `--out` + `mv` when `apksigner verify` fails
    (debug only; a failed release sign is still a hard error).
    The previous 368 MB APK signed in place fine on this same
    volume, so this may be size-related; the fallback is the
    reliable path here.
  - **Stale-artifact incident (same run)**: the second script run
    failed compiling `byok` for Android with "unresolved import
    `serde` / `thiserror` / `serde_json`" even though `byok`'s
    `Cargo.toml` is unchanged and correct. A plain
    `cargo build -p byok --target aarch64-linux-android` (same
    target, NDK env) rebuilt `byok` + `reqwest` + `thiserror` +
    `log` cleanly, after which the cargo-apk-equivalent build and
    the full script passed. Root cause not proven — most likely
    stale/corrupt fingerprints in
    `target/aarch64-linux-android/` (possibly from the earlier
    ENOSPC episode). If an Android build fails the same way again,
    rebuild the failing crate plainly for the target first
    (`cargo build -p <crate> --target aarch64-linux-android`)
    before assuming the code is broken.

### HTML / WASM — BUILT (2026-11-28)

- `packaging/html-wasm.sh` → `wasm-pack build app --target web
  --profile release --out-dir packaging/dist/html/pkg
  --out-name stanbeyond_game -- --no-default-features`. Exit 0.
  Artifact: `packaging/dist/html/pkg/stanbeyond_game_bg.wasm`
  (3,461,046 B, sha256
  `6500a53e5dd92aaf36ff4b7a0506894fe50587e7db1a70f2fefd84bebb8d6325`),
  plus `stanbeyond_game.js` (43,907 B), `stanbeyond_game.d.ts`,
  `stanbeyond_game_bg.wasm.d.ts`, `package.json`, and the loader
  page `packaging/dist/html/stanbeyond-game.html` (drives a
  `WebGame`: `init_render("app")` + `requestAnimationFrame` loop
  stepping physics and presenting frames).
- Verified without a browser: `file` reports `WebAssembly (wasm)
  binary module version 0x1 (MVP)`; the generated
  `stanbeyond_game.d.ts` exports the `WebGame` class with
  `from_project_json`, `init_render(canvas_id): Promise<void>`,
  `render_frame`, `step_ticks` / `step_seconds`, `scene_json`,
  `tick_count`, `body_count`, `object_count`, `project_name`,
  `timestep`, `version`. No headless-browser load was run in this
  VM (no browser tooling here) — **still needs a real WebGPU
  browser load**: serve `packaging/dist/html/` over HTTP and open
  `stanbeyond-game.html`.
- What blocked it, and the fixes (all in the repo, native builds
  unaffected — see Tests below):
  1. `wasmtime` / `wasmtime-wasi` unconditional in `scripting`
     (`errno` chain). Gated to `cfg(not(target_arch =
     "wasm32"))` in `crates/scripting/Cargo.toml`; `wasm` module,
     `WasmEngine` re-export and `ScriptError::Wasm` gated in
     `src/lib.rs` / `src/engine.rs` / `src/wasm.rs`, with a
     `WasmUnavailable` error on wasm32 (Lua/Basic unaffected).
  2. `mlua` vendored Lua C also cannot build for
     `wasm32-unknown-unknown` — there is no libc (clang: no
     `stdlib.h`). Gated the same way (`mlua` native-only);
     `ScriptEngine` keeps its API on wasm32 but `load_source` /
     `run_lua` / `run_basic` / debug methods return
     `ScriptError::LuaUnavailable` (Basic transpiling itself is
     pure Rust and still runs). The step-through debugger's mlua
     parts are gated identically; its plain data types
     (`PauseInfo`, `DebugOutcome`, …) still exist on wasm32.
  3. `tokio = "full"` pulled `mio`, whose net backend does not
     exist for wasm32. `tokio` is no longer a workspace
     dependency (one entry cannot express per-target features);
     `app`, `editor`, `byok`, `ai-playtest` now declare
     target-specific tokio: native `rt-multi-thread + macros +
     sync + time`, wasm32 `rt + macros + sync + time` (tokio
     refuses `rt-multi-thread` on wasm). The three
     `Runtime::new()` call sites (`editor/src/chat.rs`,
     `editor/src/modeling.rs`, `ai-playtest/src/interpreter.rs`)
     use a `new_runtime()` helper: multi-thread natively,
     current-thread builder on wasm32.
  4. `byok`: reqwest's wasm `ClientBuilder` has no `.timeout()` —
     the 120 s timeout is native-only now.
  5. `ufbx` C (FBX import) needs libc headers (`assert.h`
     missing). Gated native-only in `importers`; `import_fbx` /
     `import_fbx_bytes` return a clean `ImportError::Fbx` on
     wasm32 (GLB / glTF / OBJ still work).
  6. New `#[wasm_bindgen]` entry point: `app/src/web.rs`
     (`WebGame` — create engine, load project JSON, step real
     physics, `scene_json`, async WebGPU `init_render` on a
     `<canvas>` + `render_frame`). New wasm32-only deps in
     `app/Cargo.toml`: `wasm-bindgen 0.2.130`, `web-sys 0.3.107`,
     `wasm-bindgen-futures 0.4.80` (all MIT OR Apache-2.0,
     verified in the cached crates.io metadata), `wgpu 30` (same
     as the renderer). `render_frame` currently CLEARS to the
     scene background only — no objects are drawn yet, because
     the `renderer` crate has no surface render path (its
     `Renderer` is headless offscreen). The frame proves the
     WebGPU context / surface / present loop; per-object drawing
     needs a surface path in the renderer crate.
- wasm-pack tooling notes (VM environment, not repo code):
  `wasm-bindgen-cli 0.2.130` was not installed — wasm-pack
  installed it by compiling from crates.io (network on, ~5 min).
  wasm-pack's own binaryen (wasm-opt) download fails in this VM
  (its HTTP client cannot fetch the GitHub release asset, though
  `curl -L` fetches the same URL fine) — binaryen 130 was
  downloaded with curl, extracted to
  `~/.cache/.wasm-pack/binaryen-version_130/`, and `wasm-opt` was
  symlinked into `~/.cargo/bin/` (wasm-pack finds it on PATH);
  wasm-opt then shrank the wasm 4,902,240 → 3,461,046 B. Future
  runs need that symlink (or a working binaryen download);
  without it wasm-pack fails at the wasm-opt step AFTER producing
  the pkg output. Cosmetic wasm-pack INFOs, not errors: app
  `Cargo.toml` lacks `description` / `repository`, and no
  `LICENSE` file sits in `app/` (the workspace-root LICENSE is
  not seen by wasm-pack).
- What it needs next (not packaging): load the export in a WebGPU
  browser; per-object drawing needs the renderer surface path.

## Tests

- `cargo test -q -p stanbeyond-engine -p phone-test -p editor`
  (2026-11-28, after the entry-point work): all green —
  stanbeyond-engine 8 passed, phone-test 6 passed, editor 125
  passed (115 base + 10 `gpui`-feature tests pulled in by feature
  unification with the app's default features). `cargo test -q -p
  editor --features android-ui`: 116 passed (115 base + the
  `android_frame_renders_with_chrome` render test). `cargo check -p
  stanbeyond-engine --target aarch64-linux-android
  --no-default-features --features android-ui`: exit 0, 0 errors
  (only pre-existing workspace warnings). No failures anywhere.
  Note: the brief said the editor has 113 tests; the measured
  baseline is 115 (116 with `android-ui`).
- All packaging scripts pass `bash -n`.
- `preset_json` example verified: `apk` → Mobile Low JSON, unknown
  target → clean error, exit 1.
- WASM-gating work (2026-11-28, this run): `cargo test -p
  scripting -p byok -p importers -p editor -p ai-playtest -p
  stanbeyond-engine` (native): all green — scripting 84 passed,
  byok 12, importers 22, editor 125, ai-playtest 37,
  stanbeyond-engine 8 (lib) + 0 (bin). `cargo test --workspace`
  (native): 954 passed, 0 failed across 129 suites (one earlier
  full run exited 101 with no failing suite named; the two
  re-runs were fully green, so it was transient — exact cause not
  captured). `cargo build -p scripting --target
  wasm32-unknown-unknown`: exit 0. `packaging/html-wasm.sh`:
  exit 0 (see HTML / WASM above).

## Files added / changed

- `LICENSE` (new) — MIT, Copyright (c) 2026 Stanley Garland.
- `packaging/common.sh` (new) — shared helpers: preset resolution
  via the build-presets crate, tool checks, artifact reporting.
- `packaging/windows-exe.sh`, `packaging/debian.sh`,
  `packaging/appimage.sh`, `packaging/android-apk.sh`,
  `packaging/html-wasm.sh` (new).
- `packaging/PACKAGING-STATUS.md` (this file).
- `packaging/logs/` — per-attempt build logs.
- `packaging/tools/appimagetool-x86_64.AppImage` +
  `packaging/tools/appimagetool-squashfs-root/` — build tool only,
  never shipped inside any artifact.
- `crates/build-presets/examples/preset_json.rs` (new) — the
  packaging seam's single source of truth for preset JSON.
- `app/Cargo.toml` — lib `crate-type = ["cdylib", "rlib"]` (Android
  + wasm-pack need the cdylib); `[package.metadata.android]`
  (package `com.stanbeyond.engine`, sdk 21/34, NativeActivity).
- `crates/phone-test/src/lib.rs` — APK candidate list now includes
  the underscore `stanbeyond_engine.apk` name.
- **Android entry point (2026-11-28)** — `app/src/android.rs` (new,
  Android-only: `android_main` + event loop + touch dispatch +
  wgpu frame render); `app/Cargo.toml` — new `android-ui` feature
  (forwards to `editor/android-ui`) + Android-only
  `android-activity 0.6` dep (`native-activity` feature, MIT OR
  Apache-2.0); `app/src/lib.rs` — `mod android` (Android-only);
  `crates/phone-test/src/lib.rs` — new `DEFAULT_ACTIVITY` =
  `android.app.NativeActivity`, tests updated (no `MainActivity`
  left except an explanatory comment); `crates/phone-test/README.md`
  + `packaging/phone-test.sh` — default activity corrected;
  `packaging/android-apk.sh` — uses the app `android-ui` feature,
  deletes stale APKs before building, tolerates cargo-apk's
  in-place-sign failure and signs via `apksigner --out` fallback
  (debug only); `Cargo.lock` — `android-activity` 0.6.1 + deps.
- `packaging/README.md` — script names corrected to the real files
  (`debian.sh`, `appimage.sh`).
- **HTML / WASM gating + entry point (2026-11-28, this run)** —
  `crates/scripting/Cargo.toml` + `src/lib.rs` + `src/engine.rs` +
  `src/debugger.rs` + `src/wasm.rs` (wasmtime/wasmtime-wasi +
  mlua native-only; `LuaUnavailable` / `WasmUnavailable` stubs
  on wasm32); `Cargo.toml` (tokio removed as a workspace dep);
  `app/Cargo.toml` (target-specific tokio + wasm32-only
  wasm-bindgen / web-sys / wasm-bindgen-futures / wgpu);
  `app/src/web.rs` (new: `WebGame` wasm-bindgen entry point);
  `app/src/lib.rs` (`mod web`, wasm32-only);
  `crates/editor/Cargo.toml` + `src/chat.rs` + `src/modeling.rs`
  (target-specific tokio, `new_runtime()` helper);
  `crates/byok/Cargo.toml` + `src/lib.rs` (target-specific tokio,
  `.timeout()` native-only); `crates/ai-playtest/Cargo.toml` +
  `src/interpreter.rs` (target-specific tokio, `new_runtime()`
  helper); `crates/importers/Cargo.toml` + `src/lib.rs` (ufbx
  native-only, FBX stubs on wasm32); `packaging/html-wasm.sh`
  (loader page drives `WebGame`: init_render + rAF loop);
  `Cargo.lock` (wasm-bindgen 0.2.130 + web-sys 0.3.107 +
  wasm-bindgen-futures 0.4.80 + deps).

- **Ship build (2026-11-28, this run)** —
  `vendor/gpui/` (new: vendored gpui 0.2.2 + build.rs
  cross-compile fix, see above); root `Cargo.toml`
  (`[patch.crates-io] gpui`, + lockfile re-resolve);
  `packaging/windows-exe.sh` (release route documented,
  stale "Wine NOT installed" line fixed);
  `crates/vr-xr/Cargo.toml` + `src/openxr_backend.rs`
  (openxr dep native-only, feature gates + wasm32, real-only
  imports moved into `mod real`); `Cargo.lock`
  (gpui source now the vendored path).

## Toolchain installed in this VM during this run

- `cargo-deb 3.8.0`, `cargo-apk 0.10.0`, `cargo-ndk 4.1.2`,
  `wasm-pack 0.15.1` (`cargo install`, all in `~/.cargo/bin`).
- `wasm-bindgen-cli 0.2.130` (installed by wasm-pack compiling
  from crates.io, ~5 min, network on) + binaryen 130 (downloaded
  with `curl -L`, extracted to
  `~/.cache/.wasm-pack/binaryen-version_130/`, `wasm-opt`
  symlinked into `~/.cargo/bin/` — wasm-pack's own binaryen
  download fails in this VM; the symlink is what makes
  `html-wasm.sh` succeed).
- `llvm 18` + `clang 18.1.3`, `openjdk-21-jre-headless` (apt).
- `libxkbcommon-x11-dev` + `mesa-vulkan-drivers` reinstalled (apt).
- `wasm32-unknown-unknown` rust target (`rustup target add`).
- No secrets, keys, or keystores were added to the repo. The only
  keystore created is cargo-apk's auto-generated debug keystore at
  `~/.android/debug.keystore` (outside the workspace/repo).

### Added in the ship build (2026-11-28)

- `wine 9` (apt, wine64 works; wine32 NOT installable — i386
  multiarch breaks on held packages) + Wine prefix
  `~/.wine-sdk` (64-bit).
- `clang-18 lld-18 llvm-18` reinstalled (apt — clang had vanished
  since the v0.1 round); `/usr/lib/llvm-18/bin/clang-cl` created
  as a symlink to `clang` (Ubuntu ships no `clang-cl` binary).
- `p7zip-full` (apt) for the DXSDK extraction.
- Windows SDK fxc route: June 2010 DirectX SDK extracted to
  `~/workspace/spark-ship-tmp/dxsdk/` (1.2 GB; delete the
  extraction to reclaim space, keep `fxc/`), wrapper +
  `fxc.exe` + `D3DCompiler_43.dll` at
  `~/workspace/spark-ship-tmp/fxc/`.

## What needs real hardware / a real machine

- Windows .EXE: the RELEASE .EXE is now built in this VM (real
  fxc under Wine + vendored gpui patch — see "Ship build" above),
  but it has never been RUN. Run it on real Windows; the debug
  build it replaces was never run either.
- Android .APK: the NativeActivity entry point (`android_main` /
  `ANativeActivity_onCreate`) is in and the APK is signed; install +
  launch on a real phone via `packaging/phone-test.sh` (activity is
  now `android.app.NativeActivity` everywhere). The surface-present
  path is wired in (frames are rendered through wgpu AND presented
  to the `ANativeWindow` — proven on X11 under Xvfb, not on a
  phone), so expect the app to start and show the scene; still
  unproven on hardware.
- HTML/WASM: built 2026-11-28 (wasmtime/mlua gated, `WebGame`
  entry point added). Still needs a real WebGPU browser load of
  `packaging/dist/html/stanbeyond-game.html`, and per-object
  drawing needs the renderer surface path (render_frame clears
  only, for now).
- .deb / AppImage: install on a real Linux desktop and launch the
  editor (both were only verified `--help` under xvfb here).
