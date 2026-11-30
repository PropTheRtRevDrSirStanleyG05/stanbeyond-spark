# STANBEYOND Spark — v0.1.1

Rust game engine and editor for 2D and 3D projects. It combines a
dropdown-and-checkbox-first, no-node-graph workflow, Lua and STANBEYOND
Basic scripting (both first-class), BYOK AI integrations, and a built-in
MCP server. The repository includes an MIT license; Cargo workspace
metadata declares MIT OR Apache-2.0.

## v0.1.1 feature overview

This release brings together the editor foundation and a broad set of
engine, content, and gameplay systems. Many additions are reusable
crate-level models or APIs; each crate README describes what is wired
end-to-end and what remains an integration seam.

- **Editor and projects:** Desktop GPUI editor shell for object lists,
  inspection, event sheets, project save/load, and Play; a separate
  Android wgpu interface shares the editor state and project format.
  Projects and scenes use JSON with a GDevelop-compatible shape.
- **Rendering and simulation:** Headless wgpu scene rendering with raster
  lighting and directional shadows, plus Rapier 2D/3D fixed-step
  physics, common colliders, collision events, and deformable FEM bodies.
- **Scripting and AI tools:** Lua and the STANBEYOND Basic dialect share
  engine access; sandboxed WASM scripts, BYOK model access, offline
  references, and an MCP server with scene tools and Lua/Basic execution
  are included. AI playtesting and balancing are optional and gated.
- **Assets and creation:** GLB/glTF, OBJ, and FBX import; a searchable
  GLB/Three.js example workflow; a CC0 asset catalogue; guarded mod
  management; and live asset reimport. Additional crates cover sprites,
  animation, and other content workflows.
- **Gameplay and project data:** Dialogue and quests, enemy decision
  rules, controller outputs, animation-state and timeline models,
  particles, destructible and soft-body systems, input profiles, HUD and
  touch-control models, localization, saves, restore points, and
  persistent world-state data.
- **Networking and large worlds:** Two-peer UDP rollback networking and
  live project collaboration, plus chunk streaming, terrain, regions,
  HLOD/foliage, population, portals, and traversal systems.
- **Audio, video, and XR:** SFX synthesis, spatial-audio calculations,
  adaptive-music logic, a video playback model with an optional native
  FFmpeg decoder, and OpenXR session/stereo support.

Rendering enhancements such as ray tracing and frame generation remain
scaffolded or detection-only; several editor/gameplay systems are
headless models awaiting integration; and package builds are not proof
of real-device runtime validation. See the relevant crate documentation
for exact scope and current limitations.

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

### v0.1.1 packages and platform status

The [v0.1.1 release page](https://github.com/PropTheRtRevDrSirStanleyG05/stanbeyond-spark/releases/tag/v0.1.1)
lists the Windows x64 EXE, Debian amd64 package, Linux x86_64 AppImage,
and Android APK. The Debian package requires glibc 2.39 or newer; the
AppImage's `--help` path was smoke-tested under a virtual display. The
Windows executable has not been run on Windows, and the Android APK has
not been launched on a real device or emulator.

HTML/WASM build scripts are also present, but browser loading has not
been verified and the current web render path only clears the background
instead of drawing scene objects. Web export does not run Lua/Basic or
WASM plugins. There is no macOS target or macOS testing.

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
