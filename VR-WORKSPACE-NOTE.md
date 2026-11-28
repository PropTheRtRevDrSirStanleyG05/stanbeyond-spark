# VR/XR workspace note (item 36 — LAST of the 57)

One NEW crate, built and verified by the item-36 worker
(2026-11-28). The root `Cargo.toml` **was** edited (this is
the last item; no parallel workers remain to collide with):
`"crates/vr-xr"` is now a workspace member, and the editor
depends on it (`crates/editor/Cargo.toml`).

```toml
[workspace]
members = [
    # ... existing members ...
    "crates/collab",
    # --- Launch competitiveness round 4, item 36 (VR/XR via OpenXR) ---
    "crates/vr-xr",
]
```

## Verification (run in-tree, 2026-11-28)

```sh
export PATH="$HOME/.cargo/bin:$PATH"; export CARGO_BUILD_JOBS=2
cargo test --offline -p vr-xr -p editor
cargo test --offline -p vr-xr --no-default-features
```

Result: **vr-xr 28/28, editor 139/139 (was 132 — +7 VR
panel tests), 0 failures** — and the same 28/28 with
`--no-default-features` (no `openxr` feature: the crate
still builds and the null/mock backends cover the tests).
Full-workspace `cargo test --offline --workspace` (after
the disk-quota fix below): **145 suites, 1143 passed,
0 failed, exit 0** (v0.1 core was 955/129 suites).

## Emulator proof (Monado 21.0.0, headless, this VM)

Monado was installed from apt (`monado-service` +
`libopenxr-loader1`; Ubuntu noble). The service was started
headless (`XDG_RUNTIME_DIR=/tmp/xdg XRT_COMPOSITOR_NULL=1
monado-service`, stdin from a held-open fifo — it refuses
a redirected stdin) and left running only for the proof
runs; it is not part of the shipped engine.

- `cargo run -p vr-xr --example probe_runtime` → **runtime
  found**: `Monado(XRT) by Collabora et al 'GIT-NOTFOUND'
  21.0.0`, system `Monado: Simulated HMD`, recommended view
  size 128x128. (With the service stopped the same probe
  prints `No XR runtime: ...` and exits 0 — the graceful
  degradation path.)
- `cargo run -p vr-xr --example vulkan_session -- 5` →
  **a real session ran**: VkInstance/VkDevice created
  through `XR_KHR_vulkan_enable2` on llvmpipe, session
  started, **5 stereo frames** flowed with `tracking=Valid`,
  head poses drifting a few mm per frame (the simulated HMD
  moves), per-eye FOV 85.0° × 89.2°, predicted display
  times advancing ~50 ms/frame, session ended cleanly
  (request-exit → STOPPING → end, no XR errors). The
  runtime head pose drove a real scene camera object:
  `pos=(0.0097,-0.0037,-0.0005) rot=(0.0116,-0.0087,-0.0151)`
  after 5 frames.

Two real findings from the proof runs, both fixed in the
crate (not worked around in the example):

1. The loader refuses simultaneous `XrInstance`s
   (`ERROR_LIMIT_REACHED`): `OpenXrRuntime` now caches
   exactly one instance shared by probe + session, and any
   caller that built its own instance (to create the Vulkan
   device) must drop it before the session starts — the
   Vulkan handles outlive it.
2. The runtime requires `xrGetVulkanGraphicsDevice2KHR`
   before `xrCreateSession` (`ERROR_VALIDATION_FAILURE`
   otherwise): `begin_session` now calls it and checks the
   returned physical device is the one the renderer used.

## What is NOT proven (honest)

- **Nothing was displayed in a headset.** No
  `StereoSubmitter` is installed, so every frame ends with
  no composition layers — poses flow, the headset shows
  nothing. The renderer must implement `StereoSubmitter`
  (wrap the raw `VkImage` as a wgpu HAL external texture,
  draw the scene per eye) before anything is visible.
- **No controller input from the runtime.** The real
  backend reports controllers as `Lost`/zeroed; OpenXR
  action sets are the follow-up. The mock proves the
  consumer side.
- **No real headset, no real user.** Monado's Simulated
  HMD only. Before anyone may claim VR/XR works: a run on
  real XR hardware proving a session creates, at least one
  stereo frame pair is rendered *and composited*, and head +
  controller poses flow into the scene.

## Files

- `crates/vr-xr/` — crate (lib: `pose`, `views`,
  `runtime`, `session`, `scene`, `openxr_backend`;
  examples: `probe_runtime`, `vulkan_session`;
  `README.md`, `LICENSES.md`).
- `crates/editor/src/vr_panel.rs` — VR panel state
  (mode dropdown Off / Mock preview / Headset, enable
  checkbox, IPD, runtime status); wired into
  `EditorState` (`vr_panel`) + `FocusedPanel::Vr` +
  `editor` lib exports.
- Root `Cargo.toml` — `crates/vr-xr` member (above);
  `Cargo.lock` updated (`openxr` 0.19.0, `openxr-sys`
  0.11.0, `libloading` 0.8.9, dev-only `ash` 0.38.0).

## Environment note: disk quota (2026-11-28)

The first full-workspace runs failed to LINK the app
crate (`stanbeyond-engine` cdylib `.so`): rust-lld died
with SIGBUS and GNU ld reported "No space left on
device" — while `df` showed 6 GB free. Cause: the
overlay filesystem's write quota was exhausted
(`fallocate` failed with "Disk quota exceeded" even for
10 MB). NOT a code problem: the app had linked fine at
14:11 UTC the same day. Fix: deleted 5 stale
`libstanbeyond_engine.so` copies plus 36 stale
`target/debug/build/stanbeyond-engine/<hash>/` dirs
(old fingerprints; each held a ~1 GB stale test binary).
Headroom went from 0 to >1.2 GB and the app linked
(844 MB `.so`). The quota is a standing hazard: the
workspace's `target/` holds many more stale multi-100 MB
binaries (`mcp-server`, `renderer`, …) and the quota
will fill again on the next big rebuilds.
