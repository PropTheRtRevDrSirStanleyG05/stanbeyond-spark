# STANBEYOND Spark v0.1.0 — Ship Manifest

**Date:** 2026-11-28
**Tree:** full 57-item build (all launch + open-world items), workspace
`~/workspace/stanbeyond-game-engine/`
**Tag for release:** v0.1.0
**Repo for ship:** `stanbeyond-spark` under `PropTheRtRevDrSirStanleyG05`
(MIT, full raw source tree + these four native apps as release assets)
**Status:** ALL FOUR native apps + HTML/WASM rebuilt from the current
full tree and verified in this VM. Nothing has been pushed or uploaded
anywhere yet — the GitHub step is separate.

## Artifacts

| # | Artifact | Path in repo | Size | SHA-256 | Verification |
| --- | --- | --- | --- | --- | --- |
| 1 | Windows .EXE (release) | `packaging/dist/windows/stanbeyond-engine.exe` | 46,489,088 B | `17ea5094ecdcfa5dbb2d142af19af861458c1acbd71b0f839bff23f87f9f5c11` | PE32+ x86-64, 7 sections; embeds 16 real DXBC shader blobs (8 modules × vs/ps, fxc output); release build is half the debug size. **Never run on real Windows.** |
| 2 | Linux .deb (release) | `packaging/dist/debian/stanbeyond-spark_0.1.0_amd64.deb` | 13,288,612 B | `bc5c11499fdd6fd0484ed8a4eeef9ea210cce5c7e7efdf3bab27e8e3d6972803` | `dpkg-deb --info/--contents` clean; extracted binary runs `--help` under xvfb, exit 0, prints `stanbeyond-engine 0.1.0 — STANBEYOND Spark`. |
| 3 | Linux AppImage (release) | `packaging/dist/appimage/STANBEYOND-Spark-0.1.0-x86_64.AppImage` | 19,884,536 B | `6424b3de8f48b3d2fbb5574298ca5efe42f5e0e1b86a489affb0e487a754023f` | Runs `--help` under xvfb with `APPIMAGE_EXTRACT_AND_RUN=1`, exit 0. |
| 4 | Android .APK (debug) | `packaging/dist/android/stanbeyond-spark-debug.apk` | 548,434,289 B | `46dd0984ff6ae0698d60f94b3d4b6edd46dabbdd95d9814a1ffe3c54de4bc15d` | Signed: `apksigner verify` v1+v2+v3 true, 1 signer. `.so` exports `ANativeActivity_onCreate` + `android_main`. Manifest: package `com.stanbeyond.engine`, minSdk 21, targetSdk 34, `android.app.NativeActivity`. **Launch untested — no device/emulator in this VM; needs Stanley's phone.** **SUPERSEDED by row 6 — the release APK below replaces it as the v0.1.0 release asset; keep this file only as a fallback.** |
| 5 | HTML / WASM | `packaging/dist/html/pkg/stanbeyond_game_bg.wasm` (+ `stanbeyond-game.html` loader in `packaging/dist/html/`) | 3,466,120 B | `bff9eae3d5b7ff1305961cc9e91a6ed3c4bdbc39c7f55e2388fb17f3ce7a8abb` | Valid WebAssembly MVP module; `WebGame` exports present in the .d.ts. **No browser load run in this VM.** |
| 6 | Android .APK (release) | `packaging/dist/android/stanbeyond-spark-release.apk` | 3,563,889 B | `bf48a0a5c73eaf30c3db23c60ae7658991ba99d93b29dd6336f5d94b998ef7d2` | **REPLACES the 548 MB debug APK (row 4) as the v0.1.0 release asset.** `apksigner verify -v` (build-tools 36.0.0): v1+v2+v3 true, 1 signer, cert SHA-256 `d74288964adb031310beb55d85f952a148debc2dce7c171f0d33669611c01b16` (CN=STANBEYOND Spark, RSA 4096). `aapt2 dump badging`: package `com.stanbeyond.engine`, versionName 0.1.0, minSdk 21, targetSdk 34, native-code arm64-v8a, **NOT debuggable** (no `application-debuggable`). `lib/arm64-v8a/libstanbeyond_engine.so` stripped, 8,871,064 B, exports `ANativeActivity_onCreate` + `android_main` (llvm-nm -D). Release profile, optimized + stripped — 154× smaller than the debug APK. **Launch untested — no device in this VM; needs Stanley's phone.** |

Build note (release APK): the first release attempt (2026-11-28 ~18:30) compiled clean in 16m 29s but died at signing — `apksigner: java: not found` (no Java on PATH; the script only probes `/usr/lib/jvm`). Relaunched once with `JAVA_HOME=/home/hatch/jdk17` (Temurin 17.0.21.1, already on this VM) — rebuild from cargo cache took 1m 40s and signed + verified clean. **Future release APK builds need `JAVA_HOME=/home/hatch/jdk17` in the environment.**


## Full test run

- `cargo test --workspace` (2026-11-28, after all ship-build changes):
  **1,143 passed / 0 failed / 145 suites** (same totals as the 57/57
  completion run; the vendored-gpui patch and the vr-xr wasm gating
  changed no test counts).
- Log: `packaging/logs/cargo-test-workspace-2026-11-28-ship.log`

## What changed in the tree to ship (vs the v0.1 packaging round)

- **Windows release .EXE — the fxc block is closed in this VM.**
  Real `fxc.exe` from the June 2010 DirectX SDK (`DXSDK_Jun10.exe`,
  Microsoft download, 599 MB), extracted with 7z, run under Wine 9
  (wine64) via the wrapper `~/workspace/spark-ship-tmp/fxc/fxc-wine.sh`
  with `D3DCompiler_43.dll` alongside. `GPUI_FXC_PATH` points at the
  wrapper. The fxc tooling lives OUTSIDE the repo (Microsoft binaries
  never ship in the MIT tree). NuGet `Microsoft.Windows.SDK.CPP.x64`
  / `BuildTools` packages were checked first — neither contains
  fxc.exe. The Windows SDK installer route failed (32-bit installer,
  no wine32 in this VM). Disk cost: ~1.2 GB extracted DXSDK +
  599 MB installer in `~/workspace/spark-ship-tmp/` (delete the
  `dxsdk/` extraction to reclaim 1.2 GB; keep `fxc/`).
- **clang-18 restored** (had vanished since the v0.1 round):
  `clang-18 lld-18 llvm-18` via apt; `/usr/lib/llvm-18/bin/clang-cl`
  is a symlink to `clang` (Ubuntu ships no `clang-cl` binary;
  clang switches to MSVC driver mode by argv[0]).
- **gpui 0.2.2 cross-compile bug, fixed by vendoring.** gpui's
  build.rs gates its whole `windows` module on the HOST OS, so
  cross-compiling release from Linux never ran `compile_shaders()`
  and the lib failed on the missing `OUT_DIR/shaders_bytes.rs`.
  Fix: gpui 0.2.2 vendored at `vendor/gpui/` with a minimal build.rs
  change (HLSL precompilation in an always-compiled module that runs
  whenever the TARGET is Windows); `[patch.crates-io]` in the root
  `Cargo.toml`. The .rc embedding stays host-gated and is skipped on
  cross-builds (documented; the .EXE links without it).
- **vr-xr wasm gating (HTML/WASM fix).** `openxr-sys` does not build
  for wasm32, and VR landed after the v0.1 wasm build, so the first
  ship wasm rebuild failed on it. Fix: the `openxr` dep in
  `crates/vr-xr/Cargo.toml` is native-only, the feature gates in
  `openxr_backend.rs` also exclude wasm32 (a cargo feature is
  target-independent, so the feature alone does not gate the dep
  out), and the real-only imports moved inside `mod real`. wasm32
  builds with the feature-off path (probe reports unavailable,
  mock covers tests). `cargo check -p vr-xr` passes on wasm32 and
  native, warning-free.
- **Tree hygiene re-verified:** MIT `LICENSE` + `README.md` at
  root (README packaging section updated to the ship-build hashes
  and the release-.EXE success); no `.env`/`.pem`/`.key`/keystore/
  credentials anywhere in the tree (excluding `target/`); product
  name STANBEYOND Spark in all user-facing strings.

## Known gaps — what the release does NOT yet prove

- **Windows release .EXE never run on real Windows.** Built and
  byte-verified here only. Stanley's real-Windows launch is the
  open check.
- **APK launch untested on a real phone.** Signed, entry point
  present, surface-present path wired in (proven on X11 under
  Xvfb, not on a phone).
- **VR needs a real headset.** Monado emulator proof only (5 stereo
  frames, tracking Valid); no StereoSubmitter on real hardware, no
  controller input.
- **Multiplayer / live collaboration: loopback-only.** Two-process
  netcode proof (identical checksums 180/180 ticks) and collab
  proof are loopback only; no encryption/auth.
- **itch.io publish needs Stanley's key** + butler + project slug.
- **Web export renders background only** (`render_frame` clears;
  no objects drawn until the renderer surface path is wired into
  `web.rs`); no browser load run in this VM.
- **Item 12:** `apply_balance_suggestion` unwired.
  **Item 12:** desktop apply controls are wired; Android chat review
  controls remain open. **Item 35:** native FFmpeg CLI decoding, a
  timestamp-synchronized playback session, and fullscreen renderer upload
  are implemented and tested with a generated MP4; system `ffmpeg`/`ffprobe`
  are not bundled. Editor-driven playback, audio, and Android/Web decoder
  integration remain open. **Item 40:** custom Neo-Hookean FEM and
  Rapier contact coupling are implemented; the legacy `SoftBlob` remains
  approximate. Convex and star-shaped shells are supported, as are non-star
  volumes with an explicit conforming convex-cell decomposition; arbitrary
  automatic PLC tetrahedralization remains open. Debugger edge cases open.
  **GLB signed URLs expire ~24 h.** FBX positive test still open.
- **.deb / AppImage:** only verified `--help` under xvfb here;
  install + editor launch on a real Linux desktop is untested.

## Logs

- `packaging/logs/windows-exe-2026-11-28-ship.log`
- `packaging/logs/debian-2026-11-28-ship.log`
- `packaging/logs/appimage-2026-11-28-ship.log`
- `packaging/logs/android-apk-2026-11-28-ship.log`
- `packaging/logs/html-wasm-2026-11-28-ship.log`
- `packaging/logs/cargo-test-workspace-2026-11-28-ship.log`
