# GPUI Status — STANBEYOND Spark editor (v0.1)

Honest probe record for Zed's GPUI framework (`gpui = "=0.2.2"` on
crates.io, published 2025-10-22) building with **rustc 1.100.0** in
this VM. Probe app: `examples/gpui_probe.rs` (one window, one
label, auto-quits after ~2 s).

## Android: NO — proven by source inspection

**GPUI 0.2.2 does not target Android. Do not attempt to force it.**

Evidence (from the downloaded `gpui-0.2.2` crate source in the
local cargo registry):

- `grep -r "android"` over the entire crate (all `.rs` + `.toml`):
  **zero hits**.
- Platform modules in `src/platform/`: `linux`, `mac`, `windows`,
  `blade`, `test` — no `android`.
- `[target.*]` dependencies in `Cargo.toml` exist only for
  `cfg(any(target_os = "linux", target_os = "freebsd"))`
  (blade-graphics / Wayland / X11), macOS and Windows — no
  `target_os = "android"` cfg anywhere, no `android-activity`
  dependency.
- The editor therefore ships **two UI layers** (binding split):
  desktop = GPUI editor; Android = full wgpu UI
  (`crates/editor/src/android_ui.rs`, no GPUI anywhere in it).
  The Android UI shares `engine-core` / `renderer` with desktop
  and the same `EditorState` + project format.

## Desktop (Linux): probe build — FAILED (transitive dep, not GPUI)

Build command (run from the workspace root):

```sh
export PATH="$HOME/.cargo/bin:$PATH"
CARGO_BUILD_JOBS=1 cargo build -p editor --example gpui_probe --features gpui
```

Result (2026-11-27, rustc 1.100.0, after ~9 minutes of dependency
compilation): **the build fails in transitive dependency
`xattr 0.2.3`, before `gpui` itself is compiled.** Verbatim error:

```text
error[E0425]: cannot find value `ENOATTR` in crate `::libc`
   --> /home/hatch/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/xattr-0.2.3/src/sys/mod.rs:12:56
    |
  1 |   macro_rules! platforms {
...
 12 |               pub const ENOATTR: ::libc::c_int = ::libc::ENOATTR;
    |                                                          ^^^^^^^ not found in `::libc`
...
 37 | / platforms! {
 38 | |     "android"; "linux"; "macos" => linux_macos,
 39 | |     "freebsd"; "netbsd" => bsd
 40 | | }
    | |_- in this macro invocation
    |
note: similarly named constant `ENOSTR` defined here
   --> /home/hatch/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/libc-0.2.191/src/unix/linux_like/linux/gnu/b64/x86_64/mod.rs:424:1
    |
424 | pub const ENOSTR: c_int = 60;
    | ^^^^^^^^^^^^^^^^^^^^^^^

For more information about this error, try `rustc --explain E0425`.
error: could not compile `xattr` (lib) due to 1 previous error
```

Dependency chain (from `cargo tree -p editor --features gpui -i xattr`):

```text
xattr v0.2.3
└── zed-async-tar v0.5.0-zed
    └── gpui_http_client v0.2.2
        └── gpui v0.2.2
            └── editor v0.1.0
```

Root cause: `xattr 0.2.3` assumes `libc::ENOATTR` exists on Linux.
It does not — `ENOATTR` is a macOS/BSD constant; on Linux the
equivalent errno is `ENODATA` (61). Current `libc 0.2.191` does
not define `ENOATTR` for Linux GNU, so the crate cannot compile.
`0.2.3` is the last `0.2.x` release of `xattr` (next is `1.0.0`,
which `zed-async-tar`'s `^0.2` requirement will not accept), so
there is no newer `0.2.x` to upgrade to.

### Diagnostic: does GPUI itself build once xattr is fixed?

An isolated diagnostic build in `/tmp/gpui-probe` (later moved to
`~/workspace/.gpui-probe-diag` after `/tmp` — a 512 MB tmpfs —
filled up) with a `[patch.crates-io]` pointing at a vendored
`xattr 0.2.3` with a one-line fix: `ENOATTR` = `libc::ENODATA`
on Linux/Android, `libc::ENOATTR` elsewhere.

**Result — GPUI 0.2.2 BUILDS AND RUNS on rustc 1.100.0 in this VM**,
with three environment prerequisites:

1. The one-line `xattr` patch above (otherwise the stock build
   fails at compile time with the `ENOATTR` error quoted above).
2. System dev package `libxkbcommon-x11-dev` (otherwise the link
   fails: `rust-lld: error: unable to find library -lxkbcommon-x11`).
   The runtime library `libxkbcommon-x11.so.0` was already
   present; only the `-dev` symlink was missing. Installed
   2026-11-27 via `apt-get install -y libxkbcommon-x11-dev`
   (also pulled in `libxcb-xkb-dev`).
3. A Vulkan ICD at runtime: the first run under Xvfb panicked
   with `Failed to initialize X11 client … Unable to init GPU
   context … NoSupportedDeviceFound` because this VM had no Vulkan
   driver. Installing `mesa-vulkan-drivers` (lavapipe software
   Vulkan, `lvp_icd.json`) fixed it.

Verified run (2026-11-27, under `xvfb-run -a`):

```text
GPUI probe: window opened, ran, and exited cleanly
```

So the verdict is: **GPUI is usable for the desktop editor —
it is NOT blocked by any GPUI-side problem.** What blocks the
real workspace today is only that the `xattr` patch has not been
applied to the workspace root `Cargo.toml` (a coordinator-owned
file this subagent does not edit) and the two system packages
above are VM-level installs, not crate dependencies.

### Restore plan (for the coordinator)

1. Vendor-patch `xattr 0.2.3` (one line, `src/sys/mod.rs`):
   use `::libc::ENODATA` instead of `::libc::ENOATTR` on
   Linux/Android. Apply via `[patch.crates-io]` in the workspace
   root `Cargo.toml` (a `[patch]` cannot live in a member crate's
   manifest). The vendored copy + patch text are described here;
   the diagnostic copy lives at `~/workspace/.gpui-probe-diag/vendor/xattr`
   (a scratch copy — re-create from the registry source if needed).
2. Install the two system packages on any machine that builds the
   GPUI shell: `libxkbcommon-x11-dev` and `mesa-vulkan-drivers`
   (or any Vulkan ICD) — `apt-get install -y libxkbcommon-x11-dev
   mesa-vulkan-drivers` on Debian/Ubuntu. Both are already
   installed in this VM (2026-11-27).
3. Re-run the probe build + `xvfb-run` probe run (below). Both
   already pass in the diagnostic workspace.
4. Long-term: drop the patch when upstream fixes it — either an
   `xattr 0.2.4` release, or `zed-async-tar` moving to `xattr 1.x`.
   Do NOT pin `libc` down workspace-wide to work around this.

Run headless under Xvfb (the VM has no display; Xvfb is installed):

```sh
xvfb-run -a cargo run -p editor --example gpui_probe --features gpui
```

Expected success output: `GPUI probe: window opened, ran, and exited cleanly`.

### What the probe app is

`examples/gpui_probe.rs` follows the official `gpui-0.2.2`
`examples/hello_world.rs` structure verbatim
(`Application::new().run(...)`, `Bounds::centered`,
`WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)) }`,
`cx.open_window(...)`, `cx.new(|_| ...)`, `cx.activate(true)`),
plus an auto-quit task (`cx.spawn` + `background_executor().timer(2s)`
+ `cx.quit()`) so it terminates on its own under Xvfb.

### Result

Patch applied to the workspace 2026-11-28 (app-wiring phase):
vendored `vendor/xattr` (stock 0.2.3 + the one-line ENODATA fix,
line 13 verified present) + `[patch.crates-io]` in the workspace
root `Cargo.toml`. Verbatim build/run outcome:

```text
$ cargo build -p editor --example gpui_probe --features gpui
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 7m 26s

$ xvfb-run -a cargo run -p editor --example gpui_probe --features gpui
     Running `target/debug/examples/gpui_probe`
GPUI probe: window opened, ran, and exited cleanly
```

GPUI 0.2.2 builds and runs in this workspace. The real shell is
`crates/editor/src/shell.rs` (feature `gpui`): object list,
inspector (catalog dropdowns + checkboxes), linear When/If/Do
event sheet, scene/object list, a live Play scene viewport, chat
panel (auto-started in-process MCP with the live physics stepper),
script panel, GLB tab placeholder, mods panel. Smoke run: `cargo run -p
stanbeyond-engine -- --smoke-secs 5` (auto-quits, prints
`STANBEYOND Spark editor: window closed, exiting cleanly`).

## If GPUI builds (desktop)

The editor shell is built on it: object list panel, inspector
panel (dropdown option lists + checkbox toggles from
`engine-core` types), event sheet panel (linear When/If/Do rows,
dropdown option lists — NO node graph, NO wires, ever), scene/object
list for editing, and a native Play scene viewport. During desktop
Play, the viewport renders `PlaySession.scene` through the existing
`renderer::Renderer::render_to_image_with_camera` API into a clipped
320×180 image. It refreshes every four Play ticks on a background
worker with one replaceable pending snapshot; stale generations are
discarded after Play stops or restarts. The separate script-shapes
preview is not this scene image. The Play view follows the editor's
3D orbit/dolly controls and aims at the world origin; scene Camera
objects are intentionally not selected because this preview passes an
explicit perspective `RenderCamera`. Standard scene rendering separately
honors the active scene camera; its inspector exposes a perspective/
orthographic selector, while FOV and orthographic height remain display-only.
Asset support and placeholders follow the existing renderer. Touch target rule:
44px minimum tap targets (desktop and Android alike).

The GPUI-enabled editor library suite passed **185 tests**. The app
library suite passed **18 tests with default features** and **18 with
`--no-default-features`**. Focused viewport tests verify that scene
changes and orbit-camera changes alter the rendered image, stopping
Play clears it, and stale generations are discarded. This is code-level
validation, not visual verification in a running desktop window.

## If GPUI does NOT build (desktop)

The editor data model (`src/state.rs`, `src/catalog.rs`,
`src/mods_panel.rs`, `src/android_ui.rs`) is framework-free and
fully unit-tested on its own — the editor keeps working headless
with the same `EditorState`, and the shell plan is:

1. Record the exact compiler error here (pasted verbatim).
2. Keep the data model + fallback (state, catalogs, event-row
   editing API) as the v0.1 editor.
3. Restore GPUI when the blocker is fixed (newer `gpui` release,
   toolchain bump, or missing system library) — do NOT silently
   swap to another framework (no egui/iced as the "real" editor).

## Notes

- `gpui` is an **optional** dependency of the `editor` crate
  (`[dependencies.gpui]`, `optional = true`, feature `gpui`),
  so `cargo test -p editor` never builds GPUI.
- GPUI 0.2.2 is edition 2024; it builds with rustc 1.100.0
  (edition support is per-crate, the workspace stays 2021).
- GPUI on Linux renders with Blade (Vulkan). This VM has no
  Vulkan ICD, so running the probe needs a software Vulkan
  driver or an X11/Wayland session under Xvfb — the run step
  records whatever happens, success or failure.
