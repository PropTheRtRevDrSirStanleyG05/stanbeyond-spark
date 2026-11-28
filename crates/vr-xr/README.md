# VR/XR via OpenXR — STANBEYOND Spark, launch item 36

The engine's VR/XR layer: an OpenXR session that renders the
current scene stereoscopically and feeds head + hand tracking
poses into the scene. Own crate (`crates/vr-xr/`), wired into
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
  scene's `Camera` object (a `vr_head_camera` object is created
  when the scene has none), so the existing renderer, automatic
  lighting and physics render the VR view with no second scene
  graph. Invalid poses are refused, never applied.
- **Hands → scene + scripts** (`scene.rs`): controller poses
  keep `vr_controller_left` / `vr_controller_right` objects in
  sync; Lua/Basic scripts read them with the existing
  `get_object` calls. `VrSession::controller_state(hand)` gives
  trigger / grip / thumbstick / buttons directly. A lost
  controller is hidden, not moved to a stale pose.
- **Backends** (`runtime.rs`, `openxr_backend.rs`):
  `NullRuntime` (no runtime), `MockRuntime` (scripted
  deterministic poses — tests + Mock preview only, never
  chosen silently), `OpenXrRuntime` (the real `openxr` 0.19
  binding: loader → instance → HMD system → stereo view
  config → Vulkan session → swapchain → frame loop with
  `locate_views`).
- **Graceful degradation**: no runtime ⇒ probe reports
  unavailable, `start()` refuses, the editor runs normally.
  The `openxr` crate loads the loader dynamically, so no
  runtime is needed at link time.

## What is NOT done (honest)

- **No submitter yet**: `OpenXrRuntime` runs the full frame
  loop, but with no `StereoSubmitter` installed it ends each
  frame with no composition layers — poses flow, the headset
  shows nothing. The renderer must implement
  `StereoSubmitter::draw_eye` (wrap the raw `VkImage` as a
  wgpu HAL external texture, draw the scene with the eye's
  view/projection matrices) before anything is visible in a
  headset.
- **No controller input from the runtime yet**: the real
  backend reports controllers as `Lost` with zeroed inputs.
  OpenXR action sets (`/user/hand/left` pose + trigger/grip
  actions) are the follow-up; the `ControllerState` shape they
  must fill already exists and the mock proves the consumer
  side.
- **No session has ever run against a real runtime in this
  repo** (see "Proof" below). The Vulkan session creation,
  swapchain and frame-loop code is real OpenXR API usage that
  compiles, but it is **compile-checked only** until a runtime
  run proves it.

## Proof

Run in this VM (2026-11-28):

- `cargo test -p vr-xr -p editor` — **vr-xr 28/28, editor
  139/139, 0 failures** (editor was 132 — +7 VR panel
  tests). Same 28/28 with `--no-default-features`.
- `cargo run -p vr-xr --example probe_runtime` — prints the
  runtime probe. On a machine with no runtime it prints
  `No XR runtime: ...` and exits 0; that *is* the graceful
  degradation working.
- Emulator: Monado 21.0.0 installed from apt and run
  headless (`XRT_COMPOSITOR_NULL=1`, Simulated HMD,
  llvmpipe Vulkan). `cargo run -p vr-xr --example
  vulkan_session -- 5` ran a **real session**: VkInstance /
  VkDevice via `XR_KHR_vulkan_enable2`, session started,
  **5 stereo frames** with `tracking=Valid`, head poses
  drifting a few mm/frame, per-eye FOV 85.0° × 89.2°,
  clean session end — and the runtime head pose drove a
  real scene camera object (`pos=(0.0097,-0.0037,-0.0005)`).
  Full detail: `VR-WORKSPACE-NOTE.md` at the repo root.

## Still needs real hardware

Before anyone may claim VR/XR works: a run against a real
runtime with a real headset (or at minimum the Monado
headless session completing a frame loop) proving (1) a
session creates, (2) at least one stereo frame pair is
rendered *and composited* (needs the `StereoSubmitter`), and
(3) head + controller poses flow into the scene. Until then
the honest statement is: "session lifecycle, stereo math and
pose pipeline proven in tests; headset rendering unproven."

## Licences

`openxr` 0.19.0 + `openxr-sys` 0.11.0 are MIT/Apache-2.0 —
see LICENSES.md. No GPL anywhere. No macOS target, no
`.dylib`. No built-in AI. Dropdowns/checkboxes only.
