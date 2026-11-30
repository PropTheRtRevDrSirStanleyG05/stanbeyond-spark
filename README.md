# STANBEYOND Spark — v0.1

Rust + Lua + GPUI videogame engine. 2D+3D from day 1, no-code first
(dropdowns + checkboxes, no node graph), automatic physics + automatic
lighting via multiple dispatch, Lua AND STANBEYOND Basic scripting
(both first-class), BYOK AI only, built-in MCP server. Competing with
Unreal, Unity, Godot and GDevelop. Licence target: MIT.

## Build

```sh
export PATH="$HOME/.cargo/bin:$PATH"   # cargo/rustc live here, not default PATH
CARGO_BUILD_JOBS=2 cargo test          # 7.7 GB RAM in this VM — keep jobs low
bash scripts/native-first-smoke.sh    # bounded native-first checks; no release packaging
```

## Layout

```
app/                  binary: editor by default, --mcp-stdio / --mcp-http
crates/engine-core/   ECS-lite scene, dispatch registry, project JSON, mods
crates/physics/       Rapier 2D+3D, fixed timestep, substeps, CCD
crates/renderer/      wgpu renderer + automatic lighting (light × material)
crates/scripting/     mlua + Lua API + STANBEYOND Basic -> Lua transpiler
crates/editor/        GPUI shell on desktop; wgpu-based UI on Android (no GPUI on Android)
crates/byok/          OpenAI-compatible client, local + cloud, local keys
crates/mcp-server/    MCP stdio + localhost HTTP, tools + confirm gates
crates/glb-tab/       dataset index, search (1), RAG code-gen (2)
crates/importers/     GLB/glTF, OBJ, FBX (ufbx) -> internal format
packaging/            exe / deb / appimage / apk scripts + configs
mods/ addons/ scripts/  auto-detected mod folders (see below)
docs/examples/        DLL plugin skeleton
```

## Automatic physics + lighting

The engine owns both. The user only sets properties via dropdowns and
checkboxes; the engine handles stepping, collisions, shadows, falloff
and PBR response. Both use the same multiple-dispatch registry
(`engine-core`): physics dispatches on shape pairs like
`(Sphere, Box)`; lighting dispatches on light-type × material pairs
like `(PointLight, PBRMaterial)`. Light types: directional, point,
spot, ambient/hemisphere. Materials: PBR metallic-roughness first,
plus unlit/emissive.

## Renderer backend preference — Vulkan first

The wgpu renderer prefers **Vulkan wherever it is available,
including on Windows**; DirectX 12 is only a fallback, and hardware
with neither falls back gracefully to GLES. The order
(`renderer::preferred_backend_order()`) is Vulkan, Vulkan fallback,
DX12, DX12 fallback, any-backend fallback, GLES — one list shared by
`Renderer::new()` and the app wiring, pinned by tests.

## Mods / addons / scripts — from day one

Dedicated folders, in the engine install and per project
(`<project>/mods/`, `<project>/addons/`, `<project>/scripts/`):

| Folder | What goes in it |
| --- | --- |
| `mods/` | Full mods: JSON data packs or native plugins |
| `addons/` | Smaller packs: behaviours, materials, tools |
| `scripts/` | `.lua` and `.basic` scripts |

Auto-detection: scanned on startup AND live via a file watcher — drop
a file in and the editor lists it, no restart, no manual import. Every
entry has an enable/disable checkbox in the editor's Mods panel.

### JSON mods (safe default — data only, no code)

A folder with `manifest.json` + `mod.json`. The JSON defines objects,
event rows, behaviours and materials, validated against the schema in
`crates/engine-core/src/mods.rs` and loaded through the same ECS +
dispatch system. Example: `mods/golden-coin-pack/` (adds a Golden Coin
sprite + a pickup event).

Manifest format:

```json
{
  "name": "Golden Coin Pack",
  "version": "1.0.0",
  "engine_version": "0.1.0",
  "kind": "mod",
  "source": "json",
  "description": "Adds a golden coin object and a pickup event."
}
```

Rules: `engine_version` major.minor must match the engine
(`0.1.x` is fine for engine `0.1.1`); incompatible mods fail cleanly
with a readable error and are never loaded.

### DLL mods (native plugins — trusted code)

Windows `.dll`; Linux `.so` is the equivalent — a Windows `.dll` does
NOT load on Linux, and the engine says so instead of pretending.
There is NO macOS target: no `.dylib`, no Mac builds, no Mac testing. A native mod is a folder with `manifest.json`
plus the library, exporting one stable C ABI entry point:

```c
int stanbeyond_register(uint32_t api_version);  // 0 = ok
```

Manifest adds `"source": "native"`, `"entry_point":
"stanbeyond_register"`, `"library": "my_mod.dll"`, and a
`"permissions"` list. Skeleton: `docs/examples/dll-plugin-skeleton/`
(Rust `cdylib` + manifest — builds to `.so` / `.dll` per platform.
No macOS.)

Safety: native mods are trusted native code. They are NEVER auto-run:
opt-in per mod, disabled by default, and the editor shows a clear
trusted-code warning on first enable. MCP `enable_mod` on a native mod
likewise requires explicit `confirm: true` and returns the warning.

### WASM mods (sandboxed, one binary everywhere)

`.wasm` plugins run sandboxed via a WASI runtime (wasmtime or
equivalent, permissive licence only). One binary runs on
Windows/Linux/HTML — no trust warning like DLLs, no per-platform
rebuild. Manifest declares `"source": "wasm"` and the `.wasm`
filename in `"library"`. Hot-reloadable.

### Lua mods (restricted runtime, hot-reloadable)

`.lua` mod scripts run in the restricted Lua runtime and are
hot-reloadable: edit the file, the engine reloads it live. Each run is
capped at 5,000,000 VM instructions and each Lua state at 64 MiB;
script-visible `debug`, `package`/`require`, and `coroutine` libraries
and the `dofile`/`loadfile` globals are unavailable, and `io`/`os` are
not loaded. Manifest declares `"source": "lua"`. STANBEYOND
Basic (`.basic`) mods use the same runtime and limits (`"source":
"basic"`). The instruction cap is not a wall-clock deadline for an
individual built-in C call.

### Mod packs (single-file bundles)

`.zip` / `.sbmod` files: a `manifest.json` at the root plus the mod's
files (DLL/.so/.wasm/.lua + assets). Drop a pack into `mods/` — the
engine auto-detects it and installs it as one mod (extracted to
`mods/<mod-name>/`, path traversal rejected, existing installs are
not overwritten without confirmation). MCP tool: `install_mod_pack`.

NOT supported, by design: C# assemblies, Python mods.

### MCP tools for mods

`list_mods`, `enable_mod`, `disable_mod`, `load_json_mod`,
`install_mod_pack` (see `crates/mcp-server/README.md`).

## Platforms — no macOS

Release targets: `.EXE` (Windows), `.deb` + AppImage (Linux), `.APK`
(Android), HTML (WASM game export). **There is no macOS target:**
no Mac builds, no `.dylib`, no Mac testing.

### Packaging status — 2026-11-28, ship build from the full 57-item tree, verified in this VM (see `packaging/PACKAGING-STATUS.md`)

- **Linux .deb — BUILT + VERIFIED RUNNABLE.** `packaging/dist/debian/stanbeyond-spark_0.1.0_amd64.deb` (13,288,612 B, sha256 `bc5c1149…6972803`); extracted binary runs `--help` under xvfb, exit 0.
- **Linux AppImage — BUILT + VERIFIED RUNNABLE.** `packaging/dist/appimage/STANBEYOND-Spark-0.1.0-x86_64.AppImage` (19,884,536 B, sha256 `6424b3de…54023f`); runs `--help` under xvfb (`APPIMAGE_EXTRACT_AND_RUN=1`), exit 0.
- **Windows .EXE — RELEASE BUILT, NOT RUN.** `packaging/dist/windows/stanbeyond-engine.exe` (46,489,088 B, sha256 `17ea5094…f9f5c11`, PE32+ x86-64). The release block is closed in this VM: real `fxc.exe` (June 2010 DirectX SDK, run under Wine) + a vendored-gpui cross-compile fix (`vendor/gpui/`, `[patch.crates-io]`); the binary embeds 16 real DXBC shader blobs (8 modules × vs/ps). Never run on real Windows — that is still the open check.
- **Android .APK — BUILT + SIGNED, LAUNCH UNTESTED.** `packaging/dist/android/stanbeyond-spark-debug.apk` (548,434,289 B, sha256 `46dd0984…de4bc15d`); apksigner v1+v2+v3 true; `ANativeActivity_onCreate` + `android_main` exported; renderer surface-present path implemented (proven on a real X11 window under Xvfb) and wired into `android_main`. No device/emulator in this VM — install + launch on a real phone is still untested.
- **HTML/WASM — BUILDS, BROWSER LOAD UNTESTED.** `packaging/dist/html/` (`stanbeyond_game_bg.wasm`, 3,466,120 B, sha256 `bff9eae3…ce7a8abb`); `WebGame` entry point (`from_project_json`, `init_render`, `render_frame`, `step_ticks`/`step_seconds`, `scene_json`). No browser load run in this VM. `render_frame` currently only clears to the background — no objects drawn until the renderer's surface path is wired into `web.rs`. No Lua/Basic/Wasm-plugin execution or FBX import in the web export (wasmtime/mlua/ufbx are native-only there). The OpenXR dependency is also native-only (vr-xr gates it out on wasm32).

## UI split by platform

- **Desktop** (Windows .EXE, Linux .deb/AppImage): GPUI editor —
  three separate tabs (2D viewport, 3D viewport, 3D Modeling tab)
  plus inspector, object list, event sheet.
- **Android** (.APK, engine itself running on Android): FULL WGPU UI.
  No GPUI on Android — GPUI does not target Android, and it is not
  forced. The Android UI is wgpu-based, with the same dropdown/checkbox
  scripting, same project format, same touch-friendly layout, and the
  same MCP/BYOK/GLB features where feasible. It shares the engine-core
  / physics / renderer / scripting crates with desktop. The renderer is
  wgpu on ALL platforms; only the editor UI layer differs.

## Android — the engine itself runs on Android

The engine is Android-compatible via `.APK` — not just games exported
to APK. The editor/engine runs on Android with a touch-friendly UI
(large tap targets, same dropdown/checkbox scripting, same project
format). v0.1 includes the Android build path (cargo-apk / cargo-ndk)
and documents what runs on Android in v0.1 vs what is desktop-only
for now:
- Runs on Android in v0.1: project load/save (same GDevelop-compatible
  JSON), scene editing via dropdowns/checkboxes, 2D+3D play with
  physics, GLB tab library search, Lua/Basic + WASM mods.
- Desktop-only for now: native DLL/.so mods (Android uses WASM/Lua
  mods instead), GPUI editor shell (Android uses the wgpu UI instead),
  HTML export packaging (done on desktop).
See `packaging/` for the per-target build scripts.

## Physics — automatic + automatic collision setup

The engine owns physics. The user sets mass/friction/bounce/gravity
via dropdowns/checkboxes; the engine owns stepping (fixed timestep,
substepping, CCD). Rapier 2D+3D (MIT/Apache) for v0.1; Jolt is the
later swap, behind the dispatch layer.

**Automatic collision setup:** when you place an object in the game
viewport, physics auto-detects the best collision method and
auto-adds collisions per object — no manual collider setup required.

| Object | Collider picked |
| --- | --- |
| Boxy prop | Box |
| Round prop | Sphere |
| Character-like (tall, narrow) | Capsule |
| Complex static mesh | Convex Hull (or Trimesh for static concave) |
| Dynamic concave mesh | Convex Hull (never Trimesh — too slow) |
| Terrain / heightmap | Heightfield |
| Flat 2D sprite | Box / Circle 2D |

Accuracy vs performance is picked per object (static vs dynamic,
size, poly count, concave vs convex). The inspector shows what was
picked as a dropdown the user can override — auto is the default,
manual is the exception — plus a per-object "Auto Collider" on/off
checkbox. Works for imported GLB/FBX/OBJ too: the collider is
generated from the imported mesh on import/placement, not just
primitives.

## Automatic lighting — tiered to full ray tracing

The engine owns lighting. The user places a light and picks
type/intensity via dropdowns/checkboxes; the engine handles shadows,
falloff and PBR response. Dispatch is light-type × material, and the
dispatch picks the shader / RT pipeline per pair AND per tier.

Tiers, lowest to highest:

| Tier | What it is | v0.1 status |
| --- | --- | --- |
| (1) Raster PBR | Raster PBR with shadow maps | Working in v0.1 |
| (2) RT shadows + reflections | Ray-traced shadows + reflections | Scaffolded in v0.1, hardware detection |
| (3) RT global illumination | Ray-traced global illumination | Scaffolded / roadmap (see renderer README) |
| (4) Full path tracing | Full path tracing / full ray tracing | Roadmap — do NOT claim it works in v0.1 |

Quality dropdown: Auto (engine picks the highest tier the hardware
supports) / Raster / Ray-Traced / Full Path Tracing. Forced tiers fall
back gracefully to raster on hardware without RT (integrated GPUs,
Android, HTML) — same scene, same project, no rework.

## Frame generation — AMD FSR + NVIDIA DLSS

Automatic + unified. The engine auto-detects GPU vendor + capability
and offers the applicable option(s) in one dropdown (Off / AMD FSR
Frame Gen / NVIDIA DLSS Frame Gen / Auto), the same setting in the
editor and in exported games.

| Standard | Licence | Hardware |
| --- | --- | --- |
| AMD FSR Frame Generation (FSR 3) | GPUOpen open source | Cross-vendor (AMD / NVIDIA / Intel where supported) |
| NVIDIA DLSS Frame Generation (DLSS 3) | NVIDIA SDK terms | NVIDIA RTX GPUs only |

v0.1: FSR path scaffolded/working where feasible in wgpu; DLSS path
scaffolded with hardware detection + documented SDK/licensing status.
DLSS is NOT claimed working in v0.1 unless the SDK is integrated and
tested on NVIDIA hardware. Android/HTML fallback = off / FSR where
supported.

## Controls — auto-detection + one binding menu

Auto-detection: keyboard, mouse, gamepads (Xbox / PlayStation /
Switch Pro / generic HID), touch on Android, with hot-plug
connect/disconnect. No manual device setup — plug a gamepad in, the
engine lists it.

ONE binding system + ONE menu UI, used in both the editor and every
game exported from the engine (HTML, EXE, Linux, APK): same look,
same dropdown/checkbox style, same remapping flow. Actions, not raw
keys — Move, Jump, Interact, Pause, etc. bound to inputs. Remap any
action to any detected input, multiple bindings per action,
per-profile saves, sensible defaults, reset-to-defaults. Bindings are
stored in the project JSON (GDevelop-compatible) so they travel with
the game. Multiple dispatch where sensible (input-type × action), MCP
tools (`list_controls`, `bind_action`, `get_bindings`), and
STANBEYOND Basic calls (`BIND`, `UNBIND`, `RESET CONTROLS`) so the
in-app chat AI can set up controls too. Crate: `crates/input/`.

Detection in v0.1:

| Platform | Detected in v0.1 |
| --- | --- |
| Desktop (Windows/Linux) | Keyboard + mouse + gamepads (gilrs probe — verdict in the editor README) |
| Android (.APK) | Touch + gamepads where the OS exposes them |
| HTML (WASM export) | Keyboard + mouse + gamepads via the browser Gamepad API |

## AI — in-app chat + Basic/Lua flooding

BYOK only — no built-in AI, no bundled model. The built-in MCP server
(stdio + localhost HTTP) lets the connected AI use the engine:
create/move objects, set properties, add event rows, import GLB, run
play tests, manage mods. See the spec for the full tool list.

The AI interface is an **in-app chat panel** in the editor (GPUI
desktop, wgpu Android). BYOK hooks into the chat (local Ollama / LM
Studio + cloud, key stored locally). The MCP server hooks into the
chat AUTOMATICALLY — it auto-starts with the editor and auto-connects,
with no manual setup and no MCP config file for the user to wire. The
chat agent calls MCP tools directly from the chat.

The chat system prompt, MCP tool descriptions, and MCP server context
are FLOODED with the full STANBEYOND Basic language reference
(`crates/scripting/STANBEYOND-BASIC.md`, single source of truth via
`basic_reference()`) AND the full Lua engine API
(`crates/scripting/LUA-API.md`, single source of truth via
`lua_reference()`) — Lua syntax, the engine Lua API (objects,
physics, lighting, input, events, GLB import, MCP tools callable from
Lua), and 2D+3D examples in Lua as well as in Basic — so the
connected AI writes correct Lua AND correct Basic for game
development AND for the 3D Modeling Tab. The 3D Modeling Tab context
additionally includes the GLB workflow (dataset 1 library search +
dataset 2 RAG code-gen, Three.js code -> GLB export -> import), the
40 domains, and the MCP tools `import_glb` / `create_object` /
`set_property`. MCP tools: `get_basic_reference`, `get_lua_reference`,
`get_glb_workflow`, `run_lua`, `run_basic`, `create_script` (language
dropdown: `lua` | `basic`).

## Scripting — Lua AND Basic, both first-class

Code directly in Lua AND in STANBEYOND Basic (BlitzBasic/Blitz3D-
inspired, transpiles to Lua). Neither is second-class: the editor has
a code editor / script panel for Lua files (run/debug) alongside
Basic; `scripts/` auto-detects `.lua` and `.basic` scripts
(hot-reloadable); the Lua API is documented in
`crates/scripting/LUA-API.md` and the Basic dialect in
`crates/scripting/STANBEYOND-BASIC.md`. Lua (mlua) is the runtime
scripting language underneath both.

**Step-through debugger (Stanley 2026-11-27, binding — overrides the
earlier v0.1 plan of no breakpoints).** The script panel has a real
debugger: breakpoints (per file, persisted in the project), step over /
step into / step out / continue / stop, watches, locals, call stack —
for both Lua and Basic (Basic breakpoints map to Basic lines). Status:
being built in the v0.1 finish phase; a breakpoint counts as working
only when a test proves it actually stops execution.

## Launch competitiveness — 10 items, all adopted (Stanley 2026-11-27)
Phased: 1–4 first (ship-day essentials), 5–7 next (parity), 8–9 next
(network effects), 10 last. Status is tracked per item in GOAL.md and
in the v0.1 status report (listed separately from the v0.1 core) —
nothing is marked done without a test or a run proving it.
1. Three complete sample games (2D platformer, 3D adventure, top-down shooter) — BUILT — samples/coin-rush, grove-explorer, asteroid-alley (3 complete sample games, each project.json + README; quest-runner samples integration 4/4, coordinator in-tree re-run 2026-11-28).
2. Built-in free asset library (Kenney / Quaternius / Poly Pizza, CC0 only) — BUILT — asset-library 8/8 (coordinator in-tree re-run 2026-11-28); CC0-only Kenney/Quaternius/Poly Pizza entries, licences recorded (LICENSES.md), real Poly Pizza desk.glb fixture; Kenney/Quaternius entries page-only by design.
3. Guided first-game quest in the editor (AI chat guiding) — BUILT — quest-runner 6/6 lib (items 1–4: 24 tests, 0 failures, coordinator in-tree re-run 2026-11-28); quests/first-game.json + README; chat seam ChatSession::quest_state is shell-worker work.
4. In-editor profiler (frame time, draw calls, physics cost, VRAM, plain-language hints) — BUILT — profiler 6/6 (part of the 24); FrameReport model + plain-language hints; renderer seam (real draw-call counter + device-limits accessor) is shell-worker work.
5. Particle + animation editors, dropdown/checkbox style — BUILT — particles 31/31 (items 5–7: 63/63, 0 failures, coordinator in-tree re-run 2026-11-28).
6. Tilemap editor (2D) + terrain editor (3D heightmap sculpting) — BUILT — level-edit 15/15 (part of the 63/63).
7. Built-in SFX synth + mixer — BUILT — sfx 17/17 (part of the 63/63).
8. In-editor mod browser (.sbmod packs) — BUILT — mod-browser 24/24 (216 total with editor 128, engine-core 18, mcp-server 46, coordinator in-tree re-run 2026-11-28, 0 failures); local community catalog offline-first + optional remote catalog (explicit user call only), SHA-256 verification, native trust gate. Caveat: remote fetch/download has no live-network test in VM; GPUI/Android panel rendering is shell work.
9. One-click share (HTML export + publish to itch.io / shareable play link) — BUILT — share 31/31 + editor 128/128 (coordinator in-tree re-run 2026-11-28, 0 failures); export via packaging/html-wasm.sh, zip packaging, butler publish up to the key slot, local static server for the shareable link. NEEDS FROM STANLEY (by design): itch.io API key at ~/.config/stanbeyond-spark/itch.key + butler installed + itch project slug — no real itch.io publish has ever run; transport proven only against stub butler + local mock server.
10. Built-in multiplayer with rollback netcode — BUILT — netcode 26/26 lib + 3/3 two-instance, physics 30/30 + 1 doc (coordinator in-tree re-run 2026-11-28, 0 failures); GGPO-style rollback, std-only UDP, real Rapier scene adapter. TWO-PROCESS PROOF REPRODUCED BY COORDINATOR: host + join, 180 ticks each, real Rapier scene — final checksum 2ded4dc7af3cc210 on BOTH sides, 180/180 tick checksums identical, desync-free. NOT proven: LAN beyond loopback, NAT traversal, internet play, two-machine determinism.

## Launch competitiveness round 2 — items 11–18, all adopted (Stanley 2026-11-27)
Phasing: 13–17 with the main build (after round-1 items), 11–12 with the AI/chat work, 18 last (after item 10).
11. AI playtester (BYOK plays via MCP, reports stuck / too hard / easy / lost spots) — BUILT — ai-playtest 37/37 (items 11–12: 63/63, 0 failures, coordinator in-tree re-run 2026-11-28); two-gate rule implemented and test-proven (defaults fully off, master-off overrides, both-on means on). run_ai_playtest is host-routed in editor chat (not in the standalone MCP server's tools/list). OPTIONAL, opt-in, OFF by default; never runs on its own, never calls BYOK without the user asking.
12. AI difficulty balancing (repeated auto-play, tweak suggestions accepted via checkbox) — BUILT — ai-balance 26/26; two gates default OFF and enforced. run_ai_balance is host-routed in editor chat. The desktop GPUI chat now shows unchecked suggestion checkboxes and an Apply checked tweaks action, dispatches only user-selected suggestions, rechecks both live gates, and prevents the model from accepting/applying suggestions. Health applies through the documented mass_kg durability proxy; speed/spawn are honestly NotAddressable. Android chat review controls remain unwired. OPTIONAL, opt-in, OFF by default, same gating as 11.
13. Dialogue + quest system, dropdown-style — BUILT (dialogue 7/7; items 13–17 total 31/31, 0 failures, coordinator re-run in-tree).
14. Invisible versioning (every save a restore point, one-click roll back, git-backed) — BUILT (versioning 6/6).
15. Built-in save system (slots, autosave, settings as one dropdown) — BUILT (save-system 6/6).
16. One-click phone test (push the game to the Android phone over local Wi-Fi) — BUILT (code + CLI, phone-test 6/6) but BLOCKED end-to-end: no real phone push has run anywhere (needs Stanley's phone; adb exists at ~/Android/Sdk/platform-tools/adb, packaging/android-apk.sh exists — earlier "not installed / does not exist" notes were wrong).
17. Localization (one strings table, add a language from a dropdown) — BUILT (localization 6/6).
18. Live collaboration (two people editing the same project at once) — BUILT — collab 25/25 lib + 4/4 two-instance (real UDP, loopback), editor 132/132, netcode 60/60 lib (in-tree re-run 2026-11-29, 0 failures); op-based sync (Lamport stamps, per-field last-writer-wins), chunked snapshots, presence, pending join offer (accept replaces local project, decline keeps it). NOT proven: LAN beyond loopback, NAT, internet play, two-machine determinism; no encryption/auth; no ack/retry; first scene only.

## Launch competitiveness round 3 — items 19–26, all adopted (Stanley 2026-11-27)
Phasing: with the main build, after round-1/2 items.
19. Built-in sprite editor (pixel art + animation frames) — BUILT — sprite-editor 26/26 (items 19–22: 64/64, 0 failures, coordinator in-tree re-run 2026-11-28).
20. Prefabs (edit once, every copy updates) — BUILT — prefabs 10/10 (part of the 64/64).
21. Ready-made character controllers (platformer, top-down, twin-stick shooter, car) — BUILT — controllers 17/17 (part of the 64/64). Physics-setter blocker CLOSED 2026-11-28: PhysicsWorld gained set_linear_velocity / apply_force / apply_impulse / reset_forces / mass / is_grounded; PhysicsWorldSink drives live Rapier bodies (hero test: top-down controller moves a live body >3 m in 1 s, reaches 6 m/s). Caveats: is_grounded uses +Y, not gravity direction; mass() on a fixed body reports collider-derived mass; PhysicsWorldSink.apply_force clears other forces on the same body each frame (controllers own their body — intended).
22. UI/HUD editor with live preview — BUILT — hud 11/11 (part of the 64/64).
23. Cutscene/timeline editor — BUILT — timeline 9/9 (items 23–26: 40/40, 0 failures, coordinator in-tree re-run 2026-11-28).
24. Camera system (follow, shake, zoom, split-screen) — BUILT — camera 12/12 (part of the 40/40).
25. Enemy AI as dropdown rows (patrol, chase, attack, flee — no behavior trees, no node graph) — BUILT — enemy-ai 10/10 (part of the 40/40).
26. Viewport productivity (command palette Ctrl+K, grid snap, align/distribute, layers) — BUILT — viewport-tools 9/9 (part of the 40/40).

## Launch competitiveness round 4 — items 27–36, all adopted (Stanley 2026-11-27)
Phasing: 27–35 with the main build, 36 last (biggest lift of this round).
27. NavMesh + pathfinding (A* over a generated navmesh) — BUILT — navmesh 16/16 (items 27–31: 43/43, 0 failures, coordinator in-tree re-run 2026-11-28).
28. Post-processing stack (bloom, DOF, motion blur, vignette, color grading) — BUILT — postfx 8/8 (part of the 43/43).
29. Auto-LOD + occlusion culling — BUILT — lod 8/8 (part of the 43/43).
30. Water, sky and weather (procedural sky, ocean, rain/snow/fog) — BUILT — environment 6/6 (part of the 43/43).
31. Spatial audio + reverb zones — BUILT — spatial-audio 5/5 (part of the 43/43).
32. Spine 2D skeletal animation import — BUILT — spine 8/8 (items 32–35: 29/29, 0 failures, coordinator in-tree re-run 2026-11-28).
33. Rich text + font system — BUILT — rich-text 8/8 (part of the 29/29).
34. Per-platform build presets (mobile low / desktop ultra / web balanced) — BUILT — build-presets 5/5 (part of the 29/29).
35. In-game video playback — PARTIAL (native): timestamp-synchronized `VideoPlaybackSession`, optional system FFmpeg decoder, fullscreen wgpu frame composition, and a tested editor `VideoPreviewController` for open/play/pause/stop/seek/advance. The desktop GPUI editor preview panel implements transport controls and the current decoded frame, but the feature build remains unverified: dependency linking failed before editor diagnostics under disk pressure. Generated MP4 → session → GPU pixels is tested. FFmpeg is not bundled; decoding is synchronous; timeline-row integration, audio, and Android/Web decoder integration remain open. Do not claim end-to-end engine playback.
36. VR/XR via OpenXR — BUILT — vr-xr 28/28 (same 28/28 with --no-default-features), editor 139/139, full workspace 1143 passed / 0 failed / 145 suites (coordinator in-tree re-runs 2026-11-28). EMULATOR PROOF REPRODUCED BY COORDINATOR: Monado 21.0.0 headless (Simulated HMD, llvmpipe Vulkan) — probe finds the runtime (128x128 views), vulkan_session -- 5 runs a real session (5 stereo frames, tracking=Valid, per-eye FOV 85.0° x 89.2°, clean end), runtime head pose updates a real scene Camera object's transform. Standard scene rendering honors an explicit active scene camera, but OpenXR per-eye views are not connected to scene rendering. NOT proven: nothing is displayed in a headset (no StereoSubmitter — frames end with no composition layers), no runtime controller input, no real headset/user — Monado Simulated HMD only. Real-hardware run still required before claiming VR/XR works.

## Launch competitiveness round 5 — items 37–45, all adopted (Stanley 2026-11-27)
37. Animation state machine as dropdown rows — BUILT — anim-state 10/10 (items 37–41: 35/35, 0 failures, coordinator in-tree re-run 2026-11-28).
38. Baked lightmaps for static scenes — BUILT — lightmap 6/6 (part of the 35/35).
39. Destructible props — BUILT — destructible 6/6 (part of the 35/35).
40. Cloth, rope and soft-body physics — PARTIAL — custom tetrahedral Neo-Hookean FEM is renderer-connected and PhysicsWorld-owned; Rapier contact is coupled through a zero-elasticity proxy. Exact centroid-fan tetrahedralization handles closed convex surfaces; validated fans preserve closed genus-zero star-shaped surfaces with an explicit kernel point (including the concave roof-dent case); and `from_convex_cells` exactly fills a tested non-star-shaped C-prism from a conforming convex-cell decomposition. Verlet particles retain one-way projection and a mass-aware two-way Rapier contact path with linear and angular impulses. The legacy `SoftBlob` remains explicitly approximate. General automatic PLC tetrahedralization remains open, so this item is not marked complete.
41. Adaptive music — BUILT — adaptive-music 6/6 (part of the 35/35).
42. Auto touch controls for mobile exports — BUILT — touch-controls 11/11 (items 42–45: 41/41, 0 failures, coordinator in-tree re-run 2026-11-28).
43. Live asset reimport — BUILT — live-reimport 10/10 (part of the 41/41).
44. Editor layouts + live value tweaking — BUILT — editor-layouts 10/10 (part of the 41/41).
45. Platform services + monetization as optional plugins (off by default) — BUILT — platform-services 10/10 (part of the 41/41).

## Phasing rule (Stanley 2026-11-27, binding)
Do NOT hold v0.1 hostage to all 45 items. Ship the v0.1 core first (editor launches, 2D sprite + 3D GLB, physics, one event row, save/load, Play, MCP, GLB tab, chat proof), then land the rounds in order (1–2, then 3–4, then 5), with VR (36) / rollback multiplayer (10) / live collaboration (18) last. The v0.1 status report shows the core as shippable separately from the rounds, with honest per-item state.

## Open-world round — items 46–57, all adopted (Stanley 2026-11-27)
Design principle: LARGE OPEN-WORLD GAMES, WITH AS LITTLE LOADING AS POSSIBLE — ONE loading screen at boot, never again; everything after that streams in the background. Phasing: 46–48 + 51 first (foundation), 49–50 + 55 next (rendering at scale), 52–54 + 57 next (living world), 56 with the multiplayer work.
46. World streaming / chunked loading (per-frame time budget, no hitches, no loading menu) — BUILT — world-streaming 10/10 (items 46–48 + 51: 32/32, 0 failures, coordinator in-tree re-run 2026-11-28; includes streaming_walk_across_chunk_boundary — walk across a chunk boundary, no hitch, no loading screen).
47. Floating origin / origin rebasing + double-precision coordinates — BUILT — origin 7/7 (part of the 32/32).
48. Tiled terrain streaming + procedural terrain — BUILT — terrain-stream 8/8 (part of the 32/32).
49. HLOD + impostors — BUILT — hlod 11/11 (items 49–50 + 55: 31/31, 0 failures, coordinator in-tree re-run 2026-11-28).
50. Instanced foliage/grass/vegetation with wind — BUILT — foliage 10/10 (part of the 31/31).
51. World Partition-style region management + world composition editor view — BUILT — regions 7/7 (part of the 32/32).
52. NPC population (crowds, schedules, tick-rate scaling by distance) — BUILT — population 10/10 (items 52–54 + 57: 34/34, 0 failures, coordinator in-tree re-run 2026-11-28).
53. Persistent world state — BUILT — world-state 8/8 (part of the 34/34).
54. Seamless interiors via portals — BUILT — portals 8/8 (part of the 34/34).
55. Texture/mesh streaming + async shader compilation — BUILT — asset-streaming 10/10 (part of the 31/31).
56. Multiplayer interest management — BUILT — netcode lib 60/60, interest_live 4/4, interest_rollback 2/2, two_instance 3/3 (in-tree re-run 2026-11-29, 0 failures). Per-player InterestSet (radius presets 25/50/100/200 m + custom), entry → full snapshot, exit → one despawn, far entity = zero bytes; rollback convergence proven with filtering ON (far NPC suppressed 120/120 ticks). Live wiring: protocol v3 + SPK1 sequenced Entity messages, SnapshotAck retries, 60-tick keyframes, RemoteEntityView, and per-player filtering in NetSession::tick. Same loopback-only limits as item 10.
57. Vehicles, mounts and flying traversal — BUILT — traversal 8/8 (part of the 34/34).

## Built-in docs to teach devs (Stanley 2026-11-27, binding)
Three languages in the stack (Rust + Lua + custom STANBEYOND Basic), so docs inside the engine are a necessity. In-editor docs panel/tab (GPUI desktop, WGPU Android), searchable, OFFLINE — bundled with the engine, no internet needed. Content: getting started (first game in an hour, tied to the guided quest), Lua guide + engine Lua API (built on `LUA-API.md`, single source of truth), STANBEYOND Basic guide (built on `STANBEYOND-BASIC.md`, single source of truth), Rust API docs for native plugin authors (C ABI entry point, manifest, engine API surface), modding guides (.JSON/.wasm/.Lua/.sbmod), worked examples that actually run, and a cookbook (platformer movement, top-down combat, dialogue, save system). Docs must match the code — every code example is proven by a test that executes it; no documented-but-broken APIs. Reachable from the in-app chat ("how do I..." → chat quotes the doc section) and from the script panel (context help). Status: BUILT — docs 11/11 (coordinator in-tree re-run 2026-11-28); bundled offline content + search + context help + doc-example test harness proving the documented Lua/Basic examples run.

## AI optionality rule (Stanley 2026-11-27, binding)
ALL AI is optional — BYOK only, no bundled model, nothing AI runs unless enabled. Items 11 (AI playtester) and 12 (AI difficulty balancing) are DOUBLY optional: TWO gates — (1) AI enabled in general AND (2) that specific feature explicitly toggled on. Both gates default OFF. They never call the BYOK API unless both are on and the user asked. Applies in the editor UI, the chat, and MCP tool gating.
