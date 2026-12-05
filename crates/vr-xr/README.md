# VR/XR via OpenXR — STANBEYOND Spark, launch item 36

The engine's VR/XR layer: OpenXR session management, stereo view
computation, and head + hand tracking poses fed into the scene.
Stereo scene rendering/composition is not implemented yet. Own
crate (`crates/vr-xr/`), wired into
the editor as a VR panel (`crates/editor/src/vr_panel.rs` —
mode dropdown + enable checkbox + IPD, off by default).

## What it does

- **Session lifecycle** (`session.rs`): `VrSession` over a
  backend, states `Idle → Running → Idle`. `start()` requires
  VR enabled *and* a successful probe; a missing runtime is
  refused with a reason, never a crash. Lost head tracking
  holds the last valid pose so the camera never jumps.
- **Stereo views** (`views.rs`): head pose → two eye poses
  (±IPD/2 along the head's right axis), each with its own
  asymmetric FOV and OpenXR-spec projection matrix in Vulkan
  clip space (depth 0..1) — what the wgpu renderer expects.
- **Head → camera** (`scene.rs`): the head pose drives the
  first scene `Camera` object's transform (a `vr_head_camera`
  object is created when the scene has none) and makes it the
  active camera (`Scene.active_camera_id` is set, so standard
  scene rendering resolves it). Invalid poses are refused, never
  applied. OpenXR per-eye matrices are submitted only when a
  stereo submitter is installed (see below).
- **Hands → scene + scripts** (`scene.rs`): controller poses
  keep `vr_controller_left` / `vr_controller_right` objects in
  sync; Lua/Basic scripts read them with the existing
  `get_object` calls. `VrSession::controller_state(hand)` gives
  trigger / grip / thumbstick / buttons directly. A lost
  controller is hidden, not moved to a stale pose. The
  controller objects are `Model3d` placeholders with no asset —
  nothing draws a controller glyph for them yet; they exist so
  scripts can read the poses.
- **Controller input** (`openxr_backend.rs`): the real backend
  builds an OpenXR action set at session start (grip poses,
  trigger / squeeze floats, thumbstick + click, X/A, Y/B, menu,
  haptics) with suggested bindings for five standard profiles
  (`khr/simple_controller`, `oculus/touch_controller`,
  `htc/vive_controller`, `valve/index_controller`,
  `microsoft/motion_controller` — each profile gets only the
  paths it defines; a refused full list falls back to pose +
  haptic). Each frame syncs the set and reads both hands;
  `VrSession::trigger_haptic(hand, amplitude, duration_ms)`
  fires a pulse. A failed action sync degrades to `Lost`
  controllers for that frame (recorded via
  `VrSession::last_input_error`) instead of failing the frame.
- **Session install path** (`session.rs`): a session built with
  `VrSession::new` takes the renderer's stereo submitter and
  Vulkan handles later, via `VrSession::install_submitter` /
  `install_vulkan_handles` (refused by the mock/null backends
  and while a session is running). The editor holds the live
  session in `EditorState.vr_session`
  (`crates/editor/src/state.rs`).
- **Backends** (`runtime.rs`, `openxr_backend.rs`):
  `NullRuntime` (no runtime), `MockRuntime` (scripted
  deterministic poses — tests + Mock preview only, never
  chosen silently), `OpenXrRuntime` (the real `openxr` 0.19
  binding: loader → instance → HMD system → stereo view
  config → Vulkan session → swapchain → frame loop with
  `locate_views`). The frame lifecycle follows OpenXR order:
  wait frame → begin frame → acquire/wait swapchain image →
  render/release image → end frame. Failures after begin end the
  frame without layers, releasing an acquired image when needed.
- **Graceful degradation**: no runtime ⇒ probe reports
  unavailable, `start()` refuses, the editor runs normally.
  The `openxr` crate loads the loader dynamically, so no
  runtime is needed at link time.

## What is NOT done (honest)

- **No renderer submitter yet**: `OpenXrRuntime` runs the full
  frame loop and ends frames WITH a projection layer whenever a
  `StereoSubmitter` is installed, but no renderer submitter
  exists yet — the renderer worker owns it. The submit path
  itself is proven by the recording test submitter (see
  "Proof"): with `--test-submitter` the example's frames end
  with a real `CompositionLayerProjection`; without a submitter
  frames end with no layers and the headset shows nothing.
  The test submitter draws nothing, so visible output is still
  unproven until the renderer's submitter lands.
- **No controller input from a real device yet**: the action
  set is built, all five standard profiles bind against Monado,
  and the per-frame query runs — but Monado's Simulated HMD
  exposes no controllers, so the emulator reports both hands
  `Lost` with zeroed inputs. Live buttons/poses need a real
  headset (or a runtime with simulated controllers).
- **No real-headset session has run yet** (see "Proof" below for
  the Monado Simulated HMD run). The OpenXR session, swapchain and
  frame-loop code have been exercised with that runtime, but the
  hardware path and headset image composition remain unverified.
- **IPD is hardware-owned in Headset mode**: the panel's IPD
  value drives Mock preview only. In Headset mode the
  runtime-located eye poses already encode the physical IPD;
  the panel says so in the Headset status line.
- **Probe FOV is unknown until a session locates views**: the
  runtime only reports FOV on located views, so the probe
  reports `unknown` (never 0.0) before the first frame, then
  the located horizontal FOV (85.0° on Monado).

## Proof

Run in this VM (2026-12-04, Phase 2b):

- `cargo test -p vr-xr -p editor` — **vr-xr 41/41, editor
  tests blocked at the time of writing by a `collab`-crate
  compile error (E0499) from another worker's edit — NOT a
  vr-xr file; re-run once that lands**. Same 41 minus the one
  `openxr`-feature-gated install test (40/40) with
  `--no-default-features`. (Was 28/28 + editor 139/139 on
  2026-11-28.)
- `cargo run -p vr-xr --example probe_runtime` — prints the
  runtime probe. On a machine with no runtime it prints
  `No XR runtime: ...` and exits 0; that *is* the graceful
  degradation working. With Monado running: runtime found,
  128x128 views, horizontal FOV "unknown (no session has
  located views yet)".
- Emulator: Monado 21.0.0 installed from apt and run
  headless (`XRT_COMPOSITOR_NULL=1`, Simulated HMD,
  llvmpipe Vulkan; note: the `openxr` crate dlopens
  `libopenxr_loader.so` by its unversioned name, so
  `libopenxr-dev` was also installed for the `.so` symlink —
  `libopenxr-loader1` alone is not enough). `cargo run -p
  vr-xr --example vulkan_session -- 5` ran a **real session**:
  VkInstance / VkDevice via `XR_KHR_vulkan_enable2`,
  session started, **5 stereo frames** with `tracking=Valid`,
  head poses drifting a few mm/frame, per-eye FOV 85.0° ×
  89.2°, clean session end — and the runtime head pose updated
  a real scene camera object's transform
  (`pos=(0.0092,-0.0064,0.0006)`). Session states observed:
  READY → FOCUSED. All five interaction profiles bound
  (`khr/simple_controller`, `oculus/touch_controller`,
  `htc/vive_controller`, `valve/index_controller`,
  `microsoft/motion_controller`); controllers report `Lost`
  — Monado's Simulated HMD exposes no controllers, so there
  is nothing to track. Probe FOV after the session: 85.0°
  (derived from a located view).
- Composition: `cargo run -p vr-xr --example vulkan_session
  -- 5 --test-submitter` installs a recording submitter via
  `VrSession::install_submitter`: **8 `draw_eye` calls across
  5 frames** (frame 0 had `render=false`), all with non-null
  swapchain images, frames ending WITH a real
  `CompositionLayerProjection`. The test submitter draws
  nothing, so this proves submit/composition plumbing, not
  visible output.
  Full detail: `VR-WORKSPACE-NOTE.md` at the repo root.

## Still needs real hardware

Before anyone may claim VR/XR works: a run against a real
runtime with a real headset (or at minimum the Monado
headless session completing a frame loop) proving (1) a
session creates, (2) at least one stereo frame pair is
rendered *and composited* — the composition plumbing is now
proven with the test submitter, but a VISIBLE image still
needs the renderer's `StereoSubmitter` — and (3) head +
controller poses flow into the scene (head proven; controllers
need a runtime that exposes them). Until then the honest
statement is: "session lifecycle, stereo math, pose pipeline,
action sets and composition plumbing proven in tests and the
emulator; visible headset output and live controller input
unproven."

## Licences

`openxr` 0.19.0 + `openxr-sys` 0.11.0 are MIT/Apache-2.0 —
see LICENSES.md. No GPL anywhere. No macOS target, no
`.dylib`. No built-in AI. Dropdowns/checkboxes only.
