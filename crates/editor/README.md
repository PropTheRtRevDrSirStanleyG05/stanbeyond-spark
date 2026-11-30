# editor — STANBEYOND Spark (v0.1)

The editor's data model and editing API, plus the Mods panel, the
in-app chat panel, the unified binding menu, and the script panel.
The model is framework-free on purpose: the GPUI shell renders
this state on desktop, the wgpu UI renders it on Android, and the
same state drives headless/test paths.

## Panels (data model)

`EditorState` (`src/state.rs`) is the single source of truth for
one editor window:

- **Object list** — `add_object` / `remove_object` /
  `select_object` (duplicate ids and unknown ids are rejected).
  Placement hook: the moment an object lands, the engine picks
  its collider (see Automatic collision setup below) and the
  inspector shows the pick immediately.
- **Inspector** — validated setters for the selected object:
  name, kind, position, scale (> 0), visibility checkbox,
  behaviour checkboxes (`platformer`, `top_down_movement`,
  `draggable`, `physics`, `tween`, `pathfinding`), physics
  checkboxes + values + shape dropdown, light controls, material
  controls, lighting-quality + frame-gen dropdowns (scene-level),
  auto-collider checkbox + collider override dropdown, and camera
  active/projection selectors plus numeric controls for the selected
  Camera's current projection.
- **Event sheet** — linear When / If / Do rows (`EventRow`):
  `add_event_row` / `edit_event_row` / `remove_event_row` /
  `move_event_row_up|down` / `set_event_row_enabled`. Every field
  must be in the option catalogs or the call fails. **No node
  graph, no wires, ever.**
- **Play scene viewport** — while native desktop Play is active, a
  dedicated panel renders the live `PlaySession.scene` with the
  existing renderer into a clipped 320×180 image. It refreshes every
  four Play ticks on a background worker; script-drawing shapes stay
  in a separate preview. The image follows the editor's 3D orbit/dolly
  controls and aims at the world origin; scene Camera objects are not
  selected. Asset support or placeholders follow the existing renderer.
  Running-window visual behavior has not been verified.
- **Video preview** — the desktop GPUI 2D/3D viewport includes a
  native preview panel with path entry, open, play/pause, stop,
  relative seek, direct seek in seconds, and the current decoded frame.
  `VideoPreviewController<D>` exposes the latest PTS-selected frame;
  native preview uses system `ffmpeg` + `ffprobe`, which are not
  bundled. Decode and seek are synchronous and can briefly block the
  editor. Timeline rows, audio, and Android/Web decoding remain open.
- **GLB tab** — placeholder state in v0.1 (`GlbTabState`: query +
  selected asset, `search_available: false`). The real
  asset-library search + RAG code-gen live in the `glb-tab`
  crate.
- **Mods panel** — see below.
- **Chat panel** — see below.
- **Bindings menu** — see below.
- **Script panel** — see below.

## Scene camera inspector

The selected Camera can be activated for standard scene rendering and switched
between perspective and orthographic projection. The inspector edits the value
used by the current mode while preserving the inactive value: perspective
vertical FOV is bounded to **0.1–179.9 degrees**, and orthographic vertical
height to **0.001–1,000,000 world units**. The shared
`set_selected_camera_projection_value` API rejects non-finite or out-of-range
values before mutation. Desktop buttons step FOV by 5 degrees or orthographic
height by 1 world unit; Android shows the current value and provides separate
minus/plus touch targets of at least 44dp. Switching projection modes does not
reset either numeric value.

The desktop Play scene image remains an explicit orbit/dolly preview; it does
not automatically use the selected scene Camera.

## Dropdown option catalogs (`src/catalog.rs`)

`WHEN_OPTIONS`, `CONDITION_OPTIONS`, `ACTION_OPTIONS`,
`KIND_OPTIONS`, `SHAPE_OPTIONS`, `BEHAVIOUR_OPTIONS`,
`PHYSICS_FLAG_OPTIONS`, `LIGHT_TYPE_OPTIONS`,
`MATERIAL_KIND_OPTIONS`, `QUALITY_MODE_OPTIONS`,
`FRAME_GEN_MODE_OPTIONS`, `COLLIDER_KIND_OPTIONS`. Each entry is
`(value, label)`; the value is the exact string stored in the
scene. `is_valid_option` validates a value against a catalog.

## Automatic lighting (inspector)

The user picks a light type + intensity; the engine owns shadows,
falloff and PBR response (renderer crate). Inspector API on the
selected object:

- `set_light_type("directional" | "point" | "spot" | "ambient" | "hemisphere")`
  — attaches a light with sane defaults if the object has none
  (point: range 5; spot: range 10, angle 45°; ambient: 0.3;
  hemisphere: 0.6 sky-blue).
- `set_light_intensity` (>= 0), `set_light_colour` (0–1 each),
  `set_light_shadows` (checkbox), `set_light_range` (> 0),
  `set_light_angle_deg` (0–180). All require an attached light
  except `set_light_type`.
- `remove_light()` detaches it.
- Materials: `set_material_kind("pbr" | "unlit" | "emissive")`,
  `set_material_base_colour`, `set_material_metallic`,
  `set_material_roughness` (0–1), `set_material_emissive_strength`
  (>= 0).

The `shadows` checkbox is real in v0.1: the renderer runs a
1024×1024 shadow map for the first shadow-casting directional
light and the frame visibly darkens behind occluders (tested —
see renderer README). Point/spot lights do not cast shadows in
v0.1.

### Lighting tiers (inspector quality dropdown)

`set_lighting_quality("auto" | "raster" | "ray_traced" |
"full_path_tracing")` sets `Scene.lighting_quality`
(serde-defaulted to Auto). The renderer resolves it with
`engine_core::tier_for_quality(mode, rt_supported)`:

| Tier | What it is | v0.1 status |
|---|---|---|
| 1 RasterPbr | Raster PBR + shadow maps | **Real** — the only tier that renders |
| 2 RayTracedShadowsReflections | RT shadows + reflections | Scaffolded — dispatch + detection only, raster fallback draws the frame |
| 3 RayTracedGlobalIllumination | RT global illumination | Scaffolded — same as tier 2 |
| 4 FullPathTracing | Full path tracing | Scaffolded — same as tier 2 |

Auto picks the highest tier the hardware supports; forced modes
fall back gracefully to raster — never an error, same scene,
same project. On this VM the adapter (llvmpipe/lavapipe) exposes
`EXPERIMENTAL_RAY_TRACING_PIPELINES`, so Auto resolves to tier
2 — but the renderer still draws the tier-1 raster path in v0.1
(no RT pipeline exists yet). No tier is claimed to ray-trace
until it runs on RT-capable hardware. See the renderer README
for the per-platform table.

### Frame generation (inspector dropdown)

`set_frame_gen("off" | "auto" | "fsr" | "dlss")` sets
`Scene.frame_gen` (serde-defaulted to Auto). The renderer
detects the GPU vendor + capability (`frame_gen.rs`) and resolves
with `engine_core::frame_gen_for_mode`: Auto prefers DLSS on
NVIDIA RTX, else FSR where supported, else off (`None` = render
normally, never an error). **v0.1 status: no frame generation
anywhere** — detection + resolution + dropdown plumbing are real;
neither the FSR nor the DLSS SDK is integrated, so both report
unsupported on every adapter. Licences: FSR is GPUOpen open
source (MIT); DLSS is under NVIDIA's proprietary SDK terms (the
SDK is required for DLSS and is not bundled). See the renderer
README for the per-vendor, per-platform table.

## Automatic collision setup (inspector)

The engine picks the collider on placement via
`engine_core::pick_collider` (Sprite2d → Box2d; Box3d → Box;
Model3d by mesh: terrain → Heightfield, tall narrow → Capsule,
near-spherical → Sphere, non-convex static → Trimesh, else
ConvexHull). The inspector shows the pick and lets the user
override it:

- `set_auto_collider_enabled(bool)` — per-object "Auto Collider"
  checkbox (on by default).
- `set_collider_override(kind)` — collider-kind dropdown;
  `"auto"` clears the override (engine picks again), anything
  else sets `manual_override`.
- `collider_effective()` — override → picked → Box.

The physics side (Rapier shapes) lives in `crates/physics`
(separate agent); this crate owns the inspector UI + placement
hook only.

## Mods panel (`src/mods_panel.rs`)

Lists detected mods/addons/scripts with enable/disable checkboxes.
Reads the same types the engine uses (`engine_core::mods`).

- **Startup scan** — `ModsPanelState::new(roots)` scans
  `mods/` / `addons/` / `scripts/` under each root (engine
  install first, then project; later roots win on name clash).
  Detected: manifest folders (`manifest.json`), `<name>.manifest.json`
  files, JSON mod files, bare `.lua` / `.basic` scripts, bare
  `.wasm` plugins (synthetic manifests), and `.zip` / `.sbmod`
  packs (inspected via `ModPack::inspect` — zip magic + root
  manifest validated, never blindly trusted). Bare `.dll` / `.so`
  files with no manifest are ignored with a scan error (native
  mods need a manifest with entry point + library).
- **Toggles** — `set_enabled(name, enabled, confirmed)`. JSON /
  WASM / Lua / Basic mods toggle directly. Native mods return
  `EnableOutcome::NeedsConfirmation { warning }` unless the user
  already confirmed; `confirm_enable_native(name)` enables after
  explicit confirmation. Native mods are forced **disabled on
  first detection** — never auto-run. There is NO macOS target
  and no `.dylib` anywhere.
- **Packs** — `install_pack_file(path, mods_dir, overwrite)`
  extracts via `engine_core::mods::install_pack` (path-traversal
  rejected, overwrite refused unless asked) and rescans.
- **Live watching** — v0.1 watcher is polling: `ModWatcher::poll`
  re-runs the scan, so dropping a file in and polling lists it
  with no restart. A `notify`-based live watcher is a later phase.
- **Rescan preserves toggles** made in the session.

## Chat panel (`src/chat.rs`)

The in-app AI interface (GPUI desktop + Android wgpu UI share
this module; only the rendering differs).

- **BYOK only, reused client.** Talks to the user's endpoint
  through the `byok` crate's `ByokClient` (local Ollama / LM
  Studio + any OpenAI-compatible cloud endpoint, key stored
  locally only). No second client is built.
- **MCP auto-starts + auto-connects.** The MCP server runs
  in-process: `ChatSession::new` creates the MCP `SharedState`
  and immediately runs the `initialize` handshake + `tools/list`.
  No config file, no separate process. If the handshake fails the
  session records `mcp_connected() == false` and plain chat still
  works.
- **Tool-call loop.** User message → BYOK LLM → fenced
  ```tool-call JSON blocks and/or ```basic / ```lua code blocks
  → MCP tools run (scene synced in/out) and code runs (real
  transpiler + `ScriptEngine`) → results back into the chat →
  final answer. The `byok` client has no native function-calling,
  so the fenced-JSON convention is the v0.1 tool-call protocol.
- **Android wiring.** The NativeActivity app loop owns the same
  `ChatSession`, synchronizes both AI gates, attaches the app's real
  physics stepper, opens the software keyboard for chat input, and
  routes Send through `ChatSession::send`. The Android chat panel
  renders recent messages and readable status text.
- **Android balance review.** `run_ai_balance` suggestions are shown
  as unchecked rows with stat, before/after values and rationale.
  Taps change selection on `ChatSession`; Apply checked calls its
  gated `apply_accepted_balance_suggestions` method. The live AI
  gates are rechecked when applying, and per-row apply outcomes are
  displayed. Suggestions are never applied just because they were
  generated.
- **Confirmation gates are never auto-confirmed.** Destructive
  MCP tools refuse without `"confirm": true`; a refused call
  becomes a `PendingConfirmation` the UI surfaces, and only an
  explicit user confirmation re-issues it.
- **System prompt.** Built from the full STANBEYOND Basic
  reference — the scripting crate's public `basic_reference()`
  (verified present 2026-11-27; `$STANBEYOND_BASIC_PATH` still
  overrides it) — plus the 3D Modeling Tab context (dataset 1
  search + dataset 2 RAG, 40 domains, `import_glb` workflow) and
  the MCP tool catalogue. One source of truth, never a
  paraphrase. (`glb-tab`'s own context builder is not used in
  v0.1 because that crate does not compile yet — see `chat.rs`.)
- **Proof test (required, present).** `proof_basic_snippet_*`
  runs a mock BYOK endpoint (a local HTTP stub the test
  controls): the mock "AI" generates a Basic snippet, the chat
  runs it through the real transpiler + engine, and the test
  asserts the expected scene effect. The mock is the LLM only —
  the chat → MCP → scene and chat → Basic → scene paths are
  real, not stubbed.

## Binding menu + auto-detection (`src/bindings.rs`)

One binding system + one menu UI for the editor and every
exported game (HTML, EXE, Linux, APK). Uses the `input` crate's
model — no second binding model.

- `BindingsMenuState`: reads/writes the project's `InputMap`
  (`save_to_project`), per-profile saves, `reset_active_to_defaults`,
  multiple bindings per action, remap flow (select → listen →
  capture), `remove_binding` refuses to remove an action's last
  binding.
- **Auto-detection.** `BuiltinDetector` (keyboard + mouse on
  desktop, touch on Android) is the always-available backend.
  `GilrsDetector` (optional `gilrs` feature, gilrs 0.11) adds
  real gamepad hot-plug detection: `GilrsDetector::new()` +
  `poll_events()` report Connected/Disconnected `DeviceEvent`s;
  `classify_kind` maps names to Xbox / PlayStation / Switch Pro /
  Generic. **gilrs verdict (2026-11-27): builds AND runs in this
  VM** (probe: `gilrs ok: 0 gamepad(s) connected`); wired behind
  the `gilrs` feature, not default (gilrs has no Android backend).
  A pre-existing `DeviceEvent::Disconnected(DeviceInfo)` call-site
  bug in the gilrs backend was fixed 2026-11-27 — the input crate
  defines `Disconnected(String)` (device id); the feature now
  compiles and its tests pass.
- **Detection matrix (v0.1):**

  | Input | Desktop | Android | HTML |
  |---|---|---|---|
  | Keyboard / mouse | BuiltinDetector (windowing layer) | — | BuiltinDetector |
  | Touch | — | BuiltinDetector | — |
  | Gamepads (Xbox/PS/Switch Pro/generic) | gilrs feature (hot-plug) | OS gamepad path (not gilrs) | Browser gamepad API (export) |

## Script panel (`src/script_panel.rs`)

A code editor for Lua + STANBEYOND Basic, first-class side by
side. Lua runs directly on the mlua engine; Basic runs through
the real transpiler. Wasm plugins are listed, not editable.

- **Same detection the engine uses.** The list comes from
  `scripting::ScriptLoader`: recursive scan of the project's
  `scripts/` folder for `.lua` / `.sb` / `.wasm` (sorted by
  relative path = load order), optional `<stem>.manifest.json`
  manifests, enable/disable toggles. `EditorState` owns the
  panel (`scripts_panel`); point it at a project folder with
  `with_scripts_dir` / `set_scripts_dir` (default: `scripts/`).
- **Open / edit / save.** One script open at a time as a text
  buffer: `open(path)`, `set_contents`, `save()` (writes to disk
  + re-scans so the file appears in the list), `save_as(name)`,
  `new_script(name, language)` (starter template), `close()`
  (discards unsaved changes — check `is_dirty()` first).
  Canonical Basic extension is `.sb`; a `.basic` file also
  opens/edits/runs as Basic, but the engine loader only
  auto-detects `.sb`, so new Basic scripts save as `.sb`.
- **Run.** `run_open(editor)` runs the open buffer (unsaved edits
  included); `run_entry(editor, name)` runs a listed entry from
  disk through the loader (disabled / incompatible / bad-manifest
  scripts fail cleanly and never execute; Wasm runs sandboxed);
  `run_all_enabled(editor)` runs every enabled entry in load
  order through one shared engine. A successful run writes the
  engine's scene back into the editor — the scene effect is real.
  A FAILED single run leaves the editor scene untouched
  (atomic); a failed script inside `run_all_enabled` keeps its
  partial effects in the shared engine, like the real engine run.
- **Debug.** Readable errors with line numbers (mlua errors carry
  the failing line — asserted in tests; Basic errors come from
  the transpiler) + print tracing (`ScriptRun::logs` captures
  `print` output, including output before a failure).
  **Step-through debugger (Stanley 2026-11-27, binding — overrides
  the earlier v0.1 no-breakpoints plan):** breakpoints, step
  over/into/out, continue/stop, watches, locals, call stack, for Lua
  AND Basic. Status: DONE 2026-11-28 — `BREAKPOINTS_SUPPORTED` is
  `true` (flipped only after the breakpoint tests passed:
  `scripting` 9 debugger tests + `editor` 7 panel tests, all green).
  Breakpoints are per file, toggled by clicking a line (GPUI shell)
  or the 48dp gutter cell (Android Scripts panel), and persisted in
  the project JSON (`Project::script_breakpoints`). A debug run uses
  a scratch engine over a cloned scene and commits only on a clean
  finish; a failed run or Stop discards the partial run.
- **Live updates.** `refresh()` re-scans and reports added /
  removed / modified scripts (polling-based, same mechanism as
  the Mods watcher); `hot_reload(editor)` re-runs added + changed
  scripts, like the engine loader's `reload_changed`.
- **Syntax highlighting.** `highlight_source(source, language)`
  returns per-line spans (keyword / string / comment / number)
  for Lua (`--` comments) and Basic (`REM` / `;` comments).
- **Chat handoff.** `open_generated(name, language, source)`
  opens AI-generated code (a ```lua or ```basic block from
  `chat::extract_lua_blocks` / `extract_basic_blocks`) as an
  unsaved buffer for the user to review, edit, run and save —
  the chat never writes files by itself. A colliding name gets a
  `-2`, `-3`, … suffix so nothing is silently overwritten.
  (Wiring the chat's Send path to call this lives in the
  app-wiring phase — the panel side is ready now.)
- **Not here yet (honest list).** The `run_lua` / `run_basic` /
  `create_script` MCP tools and the `LUA-API.md` reference are
  being written by parallel agents (2026-11-27) and are not in
  `mcp-server` / `scripting` yet, so the panel does not depend
  on them.

## GPUI shell (desktop only)

> **Verdict (2026-11-27, rustc 1.100.0): GPUI 0.2.2 BUILDS AND
> RUNS in this VM** — the probe window opened and exited cleanly
> under Xvfb. Two prerequisites, both proven in the diagnostic
> workspace: a one-line vendored patch to transitive dep
> `xattr 0.2.3` (`libc::ENOATTR` does not exist on Linux; use
> `ENODATA`) applied via `[patch.crates-io]` in the workspace
> root `Cargo.toml`, and system packages `libxkbcommon-x11-dev`
> + `mesa-vulkan-drivers` (lavapipe) installed. The patch was
> applied to the real workspace 2026-11-28 (vendored
> `vendor/xattr` + `[patch.crates-io]`; probe re-verified in the
> real workspace: `cargo build -p editor --example gpui_probe
> --features gpui` then `xvfb-run -a cargo run ...` printed
> `GPUI probe: window opened, ran, and exited cleanly`). Full
> error, proof run, and restore plan: `GPUI_STATUS.md`. No other
> framework has been swapped in (no egui/iced as the "real"
> editor).

The GPUI shell is **built** (`src/shell.rs`, feature `gpui`,
launched by the app binary): object list, inspector (incl.
light / material / quality / frame-gen / collider controls),
linear When/If/Do event sheet (dropdowns only, no node graph),
scene/object list for editing, plus a native Play scene viewport
that renders the live `PlaySession.scene` offscreen, GLB tab
placeholder, chat panel (auto-started in-process
MCP with the live physics stepper; BYOK only when
`STANBEYOND_BYOK_BASE_URL` is set), script panel (list / open /
run / save; chat-generated code lands as unsaved buffers),
mods panel. Play steps REAL physics (1/60 s tick, 4 substeps)
and syncs positions back. Not in the shell yet: the bindings
menu (state tested in `bindings.rs`, GPUI rendering not done)
and multi-line script editing (single-line chat input only in
v0.1). Smoke run: `cargo run -p stanbeyond-engine -- --smoke-secs 5`
(auto-quits, prints `STANBEYOND Spark editor: window closed, exiting cleanly`).

### Native Play with Lua or STANBEYOND Basic

The native desktop app injects its app-owned `PlaySession` into the
editor Play control through a small adapter, avoiding an editor-to-app
crate dependency. Play uses the currently open Lua or STANBEYOND Basic
buffer verbatim, including unsaved edits. With no open script it keeps
the existing physics-only path. A script must define `on_start()` and
`on_update(dt)`; a startup/compile error is shown as **Play failed** and
does not silently fall back to physics-only Play. This persistent
scripted path is currently native desktop only, not Android or Web/WASM.

Startup runs `on_start()` once before the initial `PhysicsWorld` is
built, so safe startup scene setup is part of the simulated starting
state. Each desktop Play-loop pass (about every 16 ms) advances exactly
one fixed physics tick (`dt = 1/60` s, four Rapier substeps), syncs
physics positions into the scene, then calls `on_update(dt)` on the same
Lua VM (Basic is transpiled into that same runtime). The editor loop
does not catch up missed wall-clock time; direct `PlaySession` callers
can instead use its fixed-step `step_seconds` accumulator.

During `on_update`, the session rejects changes that could desynchronize
live physics: physics-capable objects' kind, transform, physics/collider
state; adding a physics-capable object; or removing a body currently in
the world. On a callback error or rejected change, that callback's scene
and draw-command output are rolled back, the script runtime is disabled
for the rest of Play, and physics continues. VM globals and internal
diagnostics are not transactional. An error in `on_start()` prevents the
session from starting. During scripted desktop Play, the adapter drains
startup output and each tick's latest successful callback output into the
existing clipped 320×160-pixel GPUI shapes preview. It displays at most
128 commands per callback and keeps their emission order; a later callback
replaces the prior Play preview rather than accumulating output. A failed
callback or rejected physics edit clears that Play output as the session
rolls it back and disables the script runtime. Play output is stored
separately from manual script-run output: stopping Play restores the manual
preview, and physics-only Play leaves it unchanged. This is a shapes-only
preview, separate from the Play scene image. The scene image is rendered by
`renderer::Renderer::render_to_image_with_camera` from the current
`PlaySession.scene` at 320×180 pixels, clipped to the panel. It refreshes every
four Play ticks on a background worker with one replaceable pending snapshot;
stale generations are discarded after Play stops or restarts. It is an
offscreen image driven by the editor's 3D orbit/dolly state and aimed at
the world origin. Scene Camera objects are intentionally not selected for
this Play preview, which passes an explicit perspective `RenderCamera`.
Standard scene rendering separately honors `Scene.active_camera_id` and
supports perspective and orthographic projections. The camera inspector
can switch projection modes and edit the current FOV or orthographic height
with validated step controls. Asset support
and placeholders are inherited from the renderer.

Validation: the GPUI-enabled editor library suite passed **185 tests**. The
app library suite passed **18 tests with default features** and **18 with
`--no-default-features`**. Focused viewport tests verify that changing the
scene or editor orbit camera changes the rendered image, stopping Play clears
it, and stale generations are discarded. These tests do not verify visual
behavior in a running desktop window.

The probe app is behind the optional `gpui` feature:

```sh
CARGO_BUILD_JOBS=1 cargo run -p editor --example gpui_probe --features gpui
```

`examples/gpui_probe.rs` is the minimal probe app (one window,
one label, auto-quits after ~2 s).

The video preview panel is available from either viewport tab. Enter an
absolute path or a path relative to the folder containing the current project
file, then choose **Open**. Playback advances on a roughly 30 Hz shell timer;
the timer invokes the synchronous FFmpeg-backed controller, so large clips or
long forward seeks may stall the UI. The preview shows decoded frames but does
not yet bind to timeline rows or carry audio. Run the focused native shell
tests and feature build with:

```sh
CARGO_BUILD_JOBS=1 cargo test -p editor --features gpui video_preview_shell_tests
CARGO_BUILD_JOBS=1 cargo check -p editor --features gpui
```

The GPUI editor test target has since compiled successfully with
`CARGO_BUILD_JOBS=1 cargo test -p editor --features gpui --lib
script_draw_overlay_tests --no-fail-fast` (4 passed). This verifies the editor
feature compiles, but the focused tests do not verify video output or a running
window. The video panel still needs visual/runtime validation; the earlier
disk-full attempts did not complete the video-specific tests or feature check.

## Android wgpu UI (`src/android_ui.rs`)

Android is **full wgpu, no GPUI** (GPUI does not target Android —
proven in `GPUI_STATUS.md`). The Android UI shares `engine-core`
and `renderer` with desktop and the same `EditorState` + project
format; only the UI layer differs, behind the `android-ui` cargo
feature (desktop builds never pay for it, Android builds never
pull GPUI in).

v0.1 coverage:

| Feature | Status in v0.1 |
|---|---|
| Bottom tab bar: 2D / 3D / Objects / Inspector / Events / Mods / Modeling / Chat / Bindings / Scripts (10 tabs) | Real — labeled tabs switch panels (tested). The bar wraps to **two rows** (5 + 5) on narrow phones so every tab stays >= 44dp; wide screens keep one row |
| Object list (tap row to select) | Real (tested) |
| Inspector: visibility/behaviour/physics checkboxes, kind/light-type/material-kind dropdowns, auto-collider checkbox + collider override, lighting-quality + frame-gen dropdowns | Real — tap toggles checkbox, tap cycles dropdown (tested) |
| Event sheet: When/If/Do cells + enabled checkbox | Real — tap cycles field, tap toggles row (tested) |
| Mods panel: tap row to toggle; native mods return the trust-warning confirmation flow | Real (tested) |
| Chat panel: messages + input + Send + keyboard | Real — Android app owns `ChatSession`; taps show/hide the soft keyboard, key input edits the draft, Enter/Send calls `ChatSession::send` |
| Chat balance review: suggestion rows + checkboxes + Apply checked | Real — Android touch dispatch toggles shared-session suggestions and applies only selected rows through the live-gated API; labels and outcomes are rendered |
| Bindings menu: action rows, tap-select / tap-again-to-remap / tap-chip-to-capture | Real via `handle_tap_with_bindings` (tested) |
| Scripts panel: script list, tap row to open, Run / Save / Close buttons | Real via `handle_tap_with_scripts` (tested — open, run with real scene effect, save, close) |
| Scene view: wgpu-rendered scene behind the panels | Real — `render_android_frame` renders scene + chrome rects headlessly (tested) |
| GLB tab | Placeholder rect (search lands with `glb-tab`) |
| Scene tap-to-pick objects | Not in v0.1 (tap = no-op) |
| Dropdown option-list sheet (vs tap-to-cycle) | Not in v0.1 (tap cycles options) |
| Text / glyph rendering in the frame | Chat-only 3×5 bitmap glyphs render messages, labels, values, rationale and status; other panels remain rect-only |
| Script text editing on Android | Still not implemented; the panel reserves the editor area + Run/Save/Close |
| Live `notify` file watcher for mods | Polling rescan (`ModWatcher::poll`) — see Mods panel |
| Native DLL / `.so` mods on Android | Desktop-only (trusted code; no native loading on Android) |

All interactive targets are **>= 44dp** (layout computed from
screen size + density; asserted across phone/tablet sizes and
densities 1.0–3.0 in tests). Known limitation: the inspector does
not scroll in v0.1 — 15 rows × 48dp = 720dp, so on a short 640dp
phone the bottom rows overlap the tab bar (which wins the
hit-test) and are unreachable; tests use a tall phone
(720×1920px @ density 2 = 360×960dp). Run the frame test with:

```sh
CARGO_BUILD_JOBS=1 cargo test -p editor --features android-ui
```

Verify the crates compile for Android with:

```sh
cargo check -p renderer -p editor --target aarch64-linux-android
cargo check -p editor --features android-ui --target aarch64-linux-android
```

Note: the Android check needs an NDK clang on PATH. This VM has
NDK 26.3.11579264 at `~/Android/Sdk/ndk/26.3.11579264` but no
`CC_*_android` env vars set, so a bare `cargo check` fails in a
C build script (`zstd-sys`: `failed to find tool
"aarch64-linux-android-clang"`). With the NDK toolchain wired in
(`CC_aarch64_linux_android=…/aarch64-linux-android21-clang`,
`AR_aarch64_linux_android=…/llvm-ar`), the check proceeds — see
the session report for the exact result.

## Android (v0.1 split)

The editor data model has no platform dependencies and the
renderer is wgpu (Vulkan on Android), so both crates cross-check
for Android (see the `android-ui` section above for the commands).

Recorded split for v0.1 (see also the workspace packaging docs):

| Runs on Android (.APK) | Desktop-only for now |
|---|---|
| Project load/save (same JSON format) | Native DLL / `.so` mods (trusted code; no native loading on Android in v0.1) |
| Scene editing (same `EditorState`, dropdowns/checkboxes) | HTML export packaging |
| 2D+3D play with physics (wgpu/Vulkan render path) | GPUI editor shell (desktop only — GPUI does not target Android) |
| GLB tab search (once `glb-tab` is wired) | |
| Lua / Basic + WASM mods (sandboxed) | |
| Script panel: list / open / run / save (touch Run/Save/Close) | Script text editing needs the shell keyboard (same as chat input) |

Editor UI on Android must be touch-friendly: 44px minimum tap
targets, same dropdown/checkbox scripting, same project format.
The Android UI is the wgpu UI in `src/android_ui.rs` — not GPUI,
not a port of the desktop shell. The renderer and data model need
no changes between platforms; only the UI layer differs.

## Tests

The current focused GPUI preview test target compiled and passed
`CARGO_BUILD_JOBS=1 cargo test -p editor --features gpui --lib
script_draw_overlay_tests --no-fail-fast` (**4/4**). The app library tests
passed **18/18** with `--no-default-features` and **18/18** with default
GPUI features; these cover app-session draw forwarding, Lua/Basic parity,
physics-only output, callback rollback and Play lifecycle behavior. The GPUI
tests cover separation of manual and Play buffers, the 128-command bound,
emission order, coordinate translation and path construction. No running
editor window or rendered pixels were verified, and the full editor test suite
was not rerun in this continuation. Historical editor baseline: **84 tests,
all headless, 0 failed** (2026-11-27). Historical feature runs: **85** with
`--features android-ui` (adds the GPU frame render test), **86** with
`--features gilrs` (adds the 2 gilrs detector tests).

| Module | Tests | What they cover |
|---|---|---|
| `android_ui` | 26 | 44dp minimums at 4 screen sizes + densities, tab wrap/switching, object select, inspector checkbox/dropdown taps, event cells, mods toggle + native confirmation, chat input/send, balance review selection + gated apply, readable tab/chat glyphs, bindings, scripts and overlay rects. +1 frame test with `android-ui` |
| `bindings` | 7 | defaults (8 actions), remap/capture, alternate bindings, last-binding protection, profiles, reset-to-defaults, action dispatch. +2 gilrs tests with `gilrs` |
| `catalog` | 3 | catalogs non-empty + unique, example-scene event values in catalogs, unknown values rejected |
| `chat` | 11 | system prompt (full Basic reference + GLB context + no-auto-confirm rule), tool-call + Basic/Lua block extraction, mock-BYOK proof tests (Basic creates+moves object, MCP tool creates object), confirmation gate + decline, no-BYOK error, transpile error |
| `mods_panel` | 11 | scan (all three folders, Lua/Basic/WASM, packs, bad packs), invalid manifests, bare native ignored, native confirmation flow, JSON toggle, rescan preserves toggles, pack install, watcher poll, two-root merge |
| `script_panel` | 19 | scan (recursive Lua/Basic/WASM, load order), missing dir = empty, enable toggle + disabled run, open/edit/save round-trip, save-new appears in list, Lua run creates object + logs, Basic run creates+moves object, Lua syntax error carries line number, Lua runtime error readable + atomic, Basic error readable, chat handoff (unsaved + non-colliding name), `.basic` opens as Basic, Wasm open rejected, Lua + Basic highlighting, run-all order + disabled report, hot reload runs only changed, refresh reports added/removed/modified, Play source selection returns the open unsaved Lua or Basic buffer and no source for physics-only Play (new test not yet validated) |
| `state` | 15 | object add/select/remove, inspector edits, behaviour + physics checkboxes, edits-require-selection, event-row CRUD with validation, background validation, light attach/edit, material edits, light + material JSON round-trip, lighting-quality + frame-gen setters + project round-trip, auto-collider placement hook + override, GLB tab placeholder, project JSON round-trip |

Separate counts for the report: lighting 16 renderer tests
(+ light/material inspector tests in `state`); lighting-tier
tests inside those 16; frame-gen 4 renderer tests; mods panel
11; Android UI 19 (+1 frame); chat 11; bindings 7 (+2 gilrs);
auto-collider UI in `state` + `android_ui`; script panel 18;
gilrs 2.

## Files

- `src/lib.rs` — module map + re-exports.
- `src/catalog.rs` — dropdown option catalogs.
- `src/state.rs` — `EditorState` + validated editing API.
- `src/mods_panel.rs` — Mods panel: scan, toggles, native
  opt-in, pack install, polling watcher.
- `src/chat.rs` — Chat panel: BYOK client reuse, in-process MCP
  auto-start, tool-call loop, confirmation gates, system prompt
  (full Basic reference + GLB context), Lua/Basic block extraction.
- `src/bindings.rs` — Binding menu state + `BuiltinDetector` +
  `GilrsDetector` (feature-gated).
- `src/script_panel.rs` — Script panel: `ScriptLoader`-backed
  list, open/edit/save buffer, run/debug (errors with line
  numbers + print tracing + step-through debugger, being built in
  the v0.1 finish phase), highlighting, chat
  handoff (`open_generated`).
- `src/android_ui.rs` — Android wgpu UI: touch layout (10 tabs,
  2-row wrap), hit-testing, tap dispatch (incl. chat, bindings +
  scripts variants), overlay rects, feature-gated GPU frame
  render. No GPUI anywhere in this file.
- `src/android_chat_ui.rs` — Chat-specific Android layout, touch
  dispatch into the shared `ChatSession`, balance review/apply rows,
  and compact readable text rendering.
- `src/shell.rs` — GPUI desktop shell (feature `gpui` only):
  object list, inspector, event sheet, Play scene viewport, chat panel
  (auto-started MCP + live physics stepper), script panel, GLB
  tab placeholder, mods panel; Play with real physics; project
  save/load. Launched by the app binary (`launch_editor`).
- `examples/gpui_probe.rs` — minimal GPUI probe app.
- `GPUI_STATUS.md` — the honest GPUI probe result.
