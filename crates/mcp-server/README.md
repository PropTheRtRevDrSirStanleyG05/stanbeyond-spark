# STANBEYOND Spark — MCP server (`mcp-server`, v0.1)

Model Context Protocol server (MCP — confirmed, not MTP) that lets a
connected AI, via the BYOK API, actually **use** the engine: create and
move objects, set properties and physics, add event rows, import 3D
models, run play tests, and read the scene back. Built for general
coding + game development **and** the 3D Modeling tab.

Server name: `stanbeyond-engine` · version `0.1.0` · protocol `2024-11-05`.

## Transports

### stdio (default — the standard MCP transport)

```sh
stanbeyond-mcp            # or: stanbeyond-mcp --stdio
```

JSON-RPC 2.0, one request per line on stdin, one response per line on
stdout. Example session:

```
→ {"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"my-client","version":"1.0"}}}
← {"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"stanbeyond-engine","version":"0.1.0"}}}
→ {"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}
→ {"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"create_object","arguments":{"name":"Hero","kind":"sprite_2d"}}}
```

### localhost HTTP

```sh
stanbeyond-mcp --http                 # listens on 127.0.0.1:8765
stanbeyond-mcp --http 127.0.0.1:9000  # custom address
```

- `POST /mcp` — JSON-RPC 2.0 body (single request or batch array).
  Response is `application/json`.
- `GET /health` — `{"status":"ok","server":"stanbeyond-engine","version":"0.1.0"}`.
- Anything else → `404`.

## MCP surface

| Method | Result |
|---|---|
| `initialize` | `protocolVersion`, `capabilities: {"tools": {}}`, `serverInfo: {name, version}`, `instructions` (states the server speaks Lua AND STANBEYOND Basic and points at `get_lua_reference` + `get_basic_reference` + `get_glb_workflow`) |
| `ping` | `{}` |
| `tools/list` | `{tools: [{name, description, inputSchema}]}` — 27 tools |
| `tools/call` | `{content: [{type: "text", text: "<JSON result>"}]}` |

Unknown methods return JSON-RPC error `-32601`; bad params `-32602`;
unparseable input `-32700`. Notifications (requests without `id`) get
no reply. Tool failures are returned as JSON-RPC errors (`-32602`)
with a human-readable message, and are recorded in the error log
(see `get_errors`).

## Tools

All tools operate on one in-memory `engine_core::Scene` (initially an
empty scene named `Main`) behind an `Arc<Mutex<>>`. Object ids are
generated as `obj-1`, `obj-2`, … unless an explicit unique `id` is
passed to `create_object`.

| Tool | Arguments | Returns |
|---|---|---|
| `create_object` | `name?`, `kind?` (`sprite_2d` \| `model_3d` \| `box_3d` \| `light` \| `camera` \| `text`, default `sprite_2d`), `asset?`, `position?` `[x,y,z]`, `id?` | `{created: <object summary>, object_count}` |
| `move_object` | `id`, `position` `[x,y,z]` (or `x`/`y`/`z`) | `{id, position}` |
| `set_property` | `id`, `property` (`name` \| `visible` \| `asset` \| `position` \| `rotation` \| `scale`), `value` | `{id, property, value, object}` |
| `add_event_row` | `when`, `condition`, `action`, `when_arg?`, `condition_arg?`, `action_target?`, `action_arg?`, `enabled?` | `{index, event, event_count}` |
| `set_physics` | `id`, `enabled?`, `is_static?`, `mass_kg?`, `friction?`, `restitution?`, `gravity_scale?`, `ccd?`, `shape?` (`sphere` \| `box` \| `capsule` \| `mesh` \| `plane`) | `{id, physics}` |
| `import_glb` | `path`, `name?` | `{id, name, kind: "model_3d", path, format: "glb", …}` |
| `import_model` | `path`, `name?` | `{id, name, kind: "model_3d", path, format: "glb"\|"gltf"\|"obj", …}` |
| `run_play_test` | `steps?` (default 1, max 1000) | `{physics: "live" \| "simulated", live_physics: bool, tick, steps, objects: [{id, position}]}` — live when the host app injected a real physics stepper (in-process editor hosting), simulated in the standalone server |
| `read_scene` | — | `{scene: <full scene JSON>, tick}` |
| `list_objects` | — | `{count, objects: [{id, name, kind, position, …}]}` |
| `get_errors` | — | `{count, errors: [{seq, tool, message}]}` (last 100) |
| `snapshot` | — | `{format: "scene-state", object_count, event_count, tick, scene}` |
| `delete_object` | `id`, `confirm` (**must be `true`** — see below) | `{deleted, object_count}` |
| `list_mods` | `rescan?` (re-scan folders first; first call scans automatically) | `{count, enabled_count, engine_version, mod_dirs, scan_errors, mods: [{name, kind, source, folder, path, enabled, version, engine_version, compatible, requires_opt_in, entry_point, library, permissions, description}]}` |
| `enable_mod` | `name`, `confirm?` (**must be `true` for native mods** — see below) | `{name, enabled, kind, source}` (+ `warning` + `note` for native mods) |
| `disable_mod` | `name` | `{name, enabled: false, kind, source}` |
| `load_json_mod` | `path` | `{mod, path, loaded: {objects, events, behaviours_applied, materials}, object_ids}` |
| `install_mod_pack` | `path?` **or** `base64?` (exactly one), `confirm?` (**must be `true` to overwrite** an existing install) | `{installed: <mod entry>, files: [...], overwritten: bool}` |
| `get_basic_reference` | — | `{source, fallback: bool, reference: "<full Basic reference text>"}` — see Basic flooding below |
| `get_lua_reference` | — | `{source, fallback: bool, reference: "<full Lua API reference text>"}` — see Lua flooding below |
| `run_lua` | `code` (Lua source) | `{language: "lua", executed: true, logs: [...], object_count, event_count}` — genuine execution, see below |
| `run_basic` | `code` (Basic source) | `{language: "basic", executed: true, logs: [...], object_count, event_count, transpiled_lua: "<Lua that ran>"}` — genuine execution, see below |
| `create_script` | `name`, `language` (`"lua"` \| `"basic"`), `code` | `{stored: {name, language, lines}, script_count}` — validated + stored in memory only, see below |
| `get_glb_workflow` | — | `{workflow, dataset_1, dataset_2, domains: [40 slugs], domains_verified_from_local_index: 25, domains_verified_from_dataset_card_only: 15, domains_unverified: 0}` — see GLB workflow below |
| `list_controls` | — | `{devices, device_count, active_profile, profiles, bindings_by_action}` |
| `bind_action` | `action`, `input`, `device_id?`, `replace?` (default `false`) | `{action, replaced, profile, bindings: [...]}` |
| `get_bindings` | `profile?` (default: active profile) | `{profile: {name, bindings}, active_profile, profiles}` |

## STANBEYOND Basic flooding

The server context is flooded with the STANBEYOND Basic language
reference (SPEC §2), so the connected AI writes correct Basic:

- `initialize` returns `instructions` stating the server speaks
  STANBEYOND Basic and pointing at `get_basic_reference`.
- `get_basic_reference` returns the full reference text. Loader
  precedence (`src/context.rs`, `load_basic_reference()`):
  1. `STANBEYOND_BASIC_REF` env override (explicit file path wins);
  2. the scripting crate's file `crates/scripting/STANBEYOND-BASIC.md`,
     resolved from this crate's compile-time manifest dir — this is
     the single source of truth the spec names (the scripting crate
     was meant to expose `pub fn basic_reference()`; it does not
     exist yet as of 2026-11-27, so no `scripting` dependency is
     taken — that would pull mlua + wasmtime into this light server
     for one string; the reference file itself sanctions runtime
     loading);
  3. the same relative path found by walking up from the working
     directory;
  4. an embedded condensed fallback cheat-sheet, clearly marked as a
     fallback in its `Source:` header.
  The returned text always starts with a `Source: ...` header line
  recording which source was used. The result also carries
  `fallback: true` when the text is the cheat-sheet, not the full
  reference.
- The descriptions of `create_object`, `add_event_row`,
  `set_property`, `set_physics`, `import_glb` and `run_play_test`
  each name the Basic equivalent (e.g. `CREATE MODEL ...`,
  `SET "Hero", "visible", true`, `ON COLLISION ... ENDON`).

Honesty note: `STANBEYOND-BASIC.md` (2026-11-27) calls itself a
"DRAFT skeleton" and says it must match exactly what the transpiler
supports, yet it documents statements the transpiler in
`crates/scripting/src/basic.rs` does NOT run yet (`DESTROY`, `PLAY`,
`STOP`, `FUNCTION`/`ENDFUNCTION`/`RETURN`, `ON`/`ENDON`,
`ADD SCORE`, `SET PHYSICS`, `SET LIGHT`, `SET MATERIAL`, and
`CREATE` with position arguments). The loader returns the file whole
— fixing it belongs to the scripting crate — but the fallback
cheat-sheet and the tool descriptions do NOT repeat those claims:
they say "transpiler support pending" where the draft over-claims,
and the fallback documents only transpiler-verified statements.

## Lua flooding

The server context is flooded with the Lua engine API reference
(SPEC §2) next to Basic, so the connected AI writes correct Lua AND
correct Basic (Stanley 2026-11-27, binding):

- `initialize` returns `instructions` stating the server speaks Lua
  AND STANBEYOND Basic, pointing at `get_lua_reference` and
  `get_basic_reference` (plus `run_lua` / `run_basic` /
  `create_script`).
- `get_lua_reference` returns the full Lua reference text. Loader
  precedence (`src/context.rs`, `load_lua_reference()`), mirroring
  the Basic loader exactly:
  1. `LUA_API_REF` env override (explicit file path wins);
  2. the scripting crate's file `crates/scripting/LUA-API.md`,
     resolved from this crate's compile-time manifest dir — this is
     the single source of truth the spec names (loaded via the
     `lua_reference()` the scripting crate is meant to expose; that
     function does not exist yet as of 2026-11-27, and neither does
     the file — the parallel agent writing it had not landed it when
     this was built, so the fallback is what serves until then);
  3. the same relative path found by walking up from the working
     directory;
  4. an embedded condensed fallback cheat-sheet, clearly marked as a
     fallback in its `Source:` header.
  The returned text always starts with a `Source: ...` header line
  recording which source was used. The result also carries
  `fallback: true` when the text is the cheat-sheet, not the full
  reference.
- The fallback cheat-sheet documents ONLY the globals
  `register_globals` in `crates/scripting/src/engine.rs` actually
  registers — verified name by name against that function, never
  invented: `create_object`, `move_object`, `set_property`,
  `get_property`, `destroy_object`, `find_object`, `list_objects`,
  `object_count`, `add_event_row`, `event_count`, `import_glb`,
  `set_quality`, `get_quality`, `bind_control`,
  `bind_control_add`, `unbind_control`, `reset_controls`,
  `list_controls`, `get_bindings`, `print` / `log`, plus the full
  `set_property` / `get_property` key list, the eight control
  actions, and 2D + 3D examples. It also states the honest limit
  that the Lua `import_glb` registers a path without validating the
  file (unlike the MCP `import_glb` tool, which validates the glTF
  header and parses the meshes).
- The descriptions of `create_object`, `add_event_row`,
  `set_property`, `set_physics`, `import_glb` and `run_play_test`
  each name the Lua equivalent next to the Basic one (e.g.
  `create_object("name", "sprite", x, y, z)`,
  `set_property("Player", "mass", 2.0)`), and `create_script`'s
  description names both languages.

## Lua / Basic execution (`run_lua`, `run_basic`, `create_script`)

These three tools execute for real — they do not merely validate.

- `run_lua` runs Lua source against the live scene on the scripting
  crate's Lua 5.4 engine (`scripting::ScriptEngine`, mlua vendored),
  seeded with a clone of the current scene; on success the scene is
  written back, on error nothing is applied and the error is
  returned. `print` / `log` output is captured and returned as
  `logs`, with `object_count` / `event_count` after the run.
- `run_basic` transpiles Basic to Lua (`scripting::transpile`) and
  executes it exactly the same way; the transpiled Lua is returned
  as `transpiled_lua` so the caller can see what ran. A transpiler
  error (with line number) or a Lua error is returned and nothing is
  applied.
- `create_script` validates first, then stores: Lua must parse and
  run cleanly on a throwaway empty scene; Basic must transpile
  cleanly and its Lua must run cleanly the same way. A script that
  references objects that do not exist yet is NOT rejected —
  `move_object` / `set_property` on an unknown object return false
  instead of erroring, so scene-dependent scripts validate fine.
  The stored script is NOT executed against the live scene and NOT
  written to disk: scripts live in server memory for the session
  only, and persisting one to `scripts/` is an editor step (same
  in-memory-only pattern as `bind_action`). A name already stored is
  rejected — `create_script` never overwrites.

### Execution decision + weight trade-off

The MCP server depends on the `scripting` crate
(`crates/mcp-server/Cargo.toml`) for execution. That is the
deliberate choice among the three honest options:

1. **Depend on `scripting` (chosen).** One Lua runtime in the whole
   engine: the Lua a script sees through MCP is exactly the Lua the
   editor runs, including the Basic transpiler. No duplicated
   globals, no drift between two runtimes. Cost: the dependency
   pulls mlua (vendored Lua 5.4) AND wasmtime 51 + wasmtime-wasi
   (the scripting crate's WASM plugins) into the MCP server build.
   In this workspace those crates are already compiled, so the
   incremental build cost here was ~zero (the `scripting` test
   profile rebuilt in under a second, and `cargo test -p mcp-server`
   with the new dep compiled in ~17 s); a clean build pays the
   wasmtime compile, which is the heaviest part of the workspace.
2. **Depend on mlua directly and re-register the globals in
   mcp-server (rejected).** Lighter (no wasmtime) and direct state
   access, but it would duplicate ~400 lines of `register_globals`
   and create a second Lua runtime that can drift from the editor's.
3. **Validate + queue scripts for the editor to run (rejected).**
   Honest but not execution: the spec requires `run_lua` /
   `run_basic` to execute, and the tools say so in their
   descriptions. Nothing here claims execution that only validates.

### Known seams (stated in the tool descriptions too)

- **Id restart.** `ScriptEngine::with_scene` always restarts object
  ids at `obj-1` (its `next_id` starts at 1), so a script that
  creates objects while the MCP scene already holds `obj-1…` would
  produce duplicate ids. The write-back renumbers duplicates: in
  scene order the later occurrence is the script's (created objects
  are appended), so it gets a fresh `obj-N` past the highest id in
  use, exact id references in event rows are rewritten to match,
  and the MCP id counter is advanced past every id in the merged
  scene. An id freed by a scripted `destroy_object` may be reused
  by a later scripted `create_object`, unlike the MCP server's
  monotonic `fresh_id`.
- **Controls are not merged back.** The script engine starts from
  default bindings and has no API to seed its bindings from the
  server's; merging its bindings back would clobber bindings the
  user set with `bind_action`. So `bind_control` /
  `bind_control_add` / `unbind_control` / `reset_controls` inside a
  script affect only that run's private bindings. Use `bind_action`
  for the server's bindings.
- **Lua/Basic execution limits.** Each run has a 5,000,000 Lua VM-
  instruction budget and a 64 MiB Lua-state memory cap; an infinite
  Lua or Basic loop returns an error instead of running indefinitely.
  The instruction budget is not a wall-clock timeout for one built-in
  C call. The script-visible `debug`, `package`/`require`, and
  `coroutine` libraries and the `dofile`/`loadfile` globals are
  disabled; `io` and `os` are not loaded. The editor debugger retains a
  private reference to `debug` outside script globals. The whole MCP
  run still holds the state lock and writes back only on success.

## GLB workflow

`get_glb_workflow` returns the 3D Modeling Tab workflow (SPEC §3):
Dataset 1 library search over `ccore/ThreeJS-3D-GLB-Assets`
(3,918 GLBs, train 3,501 + validation 417, 40 domains) and Dataset 2
RAG code-gen (retrieve 2–3 Three.js examples from GLB-Assets
conversations + `ccore/ThreeJS-3D-Scenes`, 4,146 scenes → BYOK LLM
→ headless `node scripts/export_glb.mjs` → validate → import),
plus when to use `import_glb` (file on disk, header validation)
vs `create_object` (asset already known / primitives) vs
`set_property` (tweak the imported object afterwards). NOT
approach (3): no bundled fine-tuned model.

The 40 domains: 25 slugs are proven from real dataset rows already
on disk (`crates/glb-tab/data/_raw_meshes_train.jsonl`, 1,843 rows
parsed 2026-11-27); the other 15 are verified against the dataset
card's domain table on Hugging Face
(https://huggingface.co/datasets/ccore/ThreeJS-3D-GLB-Assets, fetched
2026-11-25 crawl) — their slugs follow the exact
lowercase/spaces-to-underscores rule that reproduces all 25
locally-proven slugs. No domain name is invented; the local index
file itself (`data/glb_assets_index.json`) is still being fetched by
the glb-tab crate, and the workflow text says so.

## Controls

`list_controls` / `bind_action` / `get_bindings` use the `input`
crate's model — actions, not raw keys — and the same types stored
as `Project.input_bindings` (`input::InputMap`, seeded from
`BindingProfile::defaults()`). Devices are seeded from the builtin
desktop detector: keyboard (`keyboard-0`) + mouse (`mouse-0`).
No OS plumbing feeds hot-plug events in v0.1, so gamepads appear
only if a platform backend reports them.

- `list_controls` — devices + current bindings per action for the
  active profile (read-only).
- `bind_action` — `action` must be one of the known default actions
  (`move_up`, `move_down`, `move_left`, `move_right`, `jump`,
  `interact`, `attack`, `pause`, taken from
  `BindingProfile::defaults()`). `input` is an `InputCode` JSON
  object (`{"key": "Space"}`, `{"mouse_button": "Left"}`,
  `{"gamepad_button": "A"}`, `{"gamepad_axis": ["LeftStickX", 1]}`,
  `{"touch": "Tap"}`) or a plain key-name string (`"Space"`).
  An optional `device_id` must be a detected device whose type
  matches the input. Without `replace` the binding is added as an
  alternate (multiple bindings per action are allowed, duplicates
  are not); with `"replace": true` all bindings for the action are
  replaced by this one (remap semantics, keeping the passed
  `device_id` — the crate's `remap()` drops it, this tool preserves
  it). Invalid action / input / device is a readable error and
  nothing is applied.
- `get_bindings` — the full active profile (or a named profile) as
  JSON.
- Read-only-safe: `bind_action` mutates only the in-memory project
  bindings (`EngineState.input_bindings`). Nothing is written to
  disk; saving to the project JSON is a separate editor step.

## Mods / addons / scripts

Dedicated folders `mods/`, `addons/`, `scripts/` (engine install +
per-project equivalents, relative to the server's working directory)
are auto-detected on first `list_mods` call and on `list_mods` with
`rescan: true`. Detection:

- A subfolder (or loose file) with a `manifest.json` is one mod,
  validated by `engine_core::mods::ModManifest::validate` (non-empty
  name/version, engine major.minor must match `0.1.0`, native mods
  must declare `entry_point` + `library`). A bad manifest is reported
  in `list_mods.scan_errors`, never silently dropped.
- A loose `.json` file that parses as a `JsonMod` (embedded manifest
  with `source: "json"`) is a JSON mod.
- Loose `.lua` / `.basic` (plus classic `.bas`) files are sandboxed
  script mods (`source: "lua"` / `"basic"`), hot-reloadable.
- A loose native library (`.dll` / `.so`) or sandboxed WASM plugin
  (`.wasm`) needs an adjacent `<name>.manifest.json` to be detected;
  without one it is reported in `scan_errors`. Windows `.DLL` /
  Linux `.so` only (Stanley 2026-11-27).

`enable_mod` / `disable_mod` toggle by mod name. Enabled state is
held in server memory for the session (re-scan preserves toggles made
this session); it is not yet persisted to disk.

`load_json_mod` validates a JSON mod file with
`engine_core::mods::JsonMod::from_json` (manifest validation +
`source` must be `"json"`) plus MCP-side checks: object-id collisions
with the live scene and duplicate ids inside the mod are refused, and
`material` members on mod objects must be objects. Object `kind`
accepts both spellings — `sprite_2d` / `model_3d` / `box_3d` (the
documented vocabulary) and serde's `sprite2d` / `model3d` / `box3d`
— normalized before validation. Loading is
atomic — on any validation error nothing is applied. On success the
mod's objects and event rows are added to the scene and the mod is
registered as enabled. Materials are parsed into each object's
`material` field (`GameObject` carries `material` in engine-core
v0.1).

`install_mod_pack` installs a mod pack — a `.zip` / `.sbmod`
single-file bundle (root `manifest.json` + mod files + assets) —
from a file `path` or `base64`-encoded bytes. It validates with
`engine_core::mods::ModPack::inspect` (zip magic `PK\x03\x04`, root
`manifest.json`, engine-version check) and installs with
`install_pack` into `mods/<sanitized mod name>/`, rejecting path
traversal (`..` / absolute entries). Refuses to overwrite an
already-installed mod of the same name without `"confirm": true`.
Returns the installed mod entry (as in `list_mods`) plus the file
list and whether it overwrote. An installed native mod is never
auto-enabled — the opt-in gate still applies to `enable_mod`
afterwards. WASM / Lua / Basic / JSON sources are sandboxed and need
no trust warning and no confirmation to enable; they are
hot-reloadable. No C# / Python mods.

## Confirmation gates

Destructive actions refuse without explicit confirmation:

- `delete_object` without `"confirm": true` returns JSON-RPC error
  `-32602`:
  `Confirmation required: delete_object is destructive. Re-run with
  "confirm": true in the arguments to delete the object.`
  `confirm: false` is refused the same way. The refusal is logged in
  `get_errors`, and the object is untouched. With `"confirm": true`
  the object is deleted.

No other v0.1 tool overwrites or deletes state, so no other tool is
gated — except `enable_mod` for native mods (below). Any future
destructive tool must follow the same rule: refuse with `-32602`
unless `confirm` is exactly `true`.

### Native-mod opt-in gate

`enable_mod` on a native (`.dll` / `.so`) mod is trusted-code opt-in
and follows the same gate: without `"confirm": true` it returns
JSON-RPC error `-32602` containing the trusted-code warning
(`TRUSTED NATIVE CODE WARNING: this mod is a native plugin … not
sandboxed … only enable mods from authors you trust`). With
`"confirm": true` it succeeds and the result carries the warning
again plus a note that the MCP server never loads native code itself
in v0.1 — enabling only records the opt-in. Native mods are also
never auto-enabled at detection: a freshly scanned native mod always
lists as `enabled: false`. JSON/script mods need no confirmation.

## Import validation (honest limits)

`import_glb` / `import_model` validate the file header/format and
then **parse the real meshes** via the `importers` crate, reporting
`mesh_count`, `vertex_count`, `triangle_count`, `material_count`
and `mesh_info` (extents / convexity), and picking the auto-collider
from the mesh analysis. A file whose meshes do not parse (e.g. a GLB
with no `asset` block) is rejected with the parser's error.

- `.glb` — file must exist, be ≥ 12 bytes, start with the `glTF`
  magic, declare glTF version 2, have a header length equal to the
  file size, and (when present) a first chunk of type `JSON` holding
  valid JSON.
- `.gltf` — must be valid JSON, an object with an `asset` member.
- `.obj` — must be UTF-8 text containing at least one vertex (`v `),
  normal, texcoord, face (`f `), object (`o `), group (`g `), or
  `mtllib` line.
- Anything else (`.fbx`, extensionless, …) is rejected in v0.1.

## Play tests (honest limits)

`run_play_test` is **simulated** in the standalone server (no physics
stepper attached): the call advances a tick counter and returns the
current object positions **unchanged**. The result says so explicitly
(`"physics": "simulated"`, `"live_physics": false`). No physics is
integrated and no physics results are faked. When the app hosts the
server in-process it injects a real stepper (`PhysicsStepper`, built
on `physics::PhysicsWorld` — see the app crate's
`real_physics_stepper`), and the same tool then steps real physics
and reports `"physics": "live"`, `"live_physics": true`, with
positions integrated and synced back into the scene.

## Snapshot (honest limits)

`snapshot` returns a **scene-state snapshot** (scene JSON + object
count + tick). It is **not a pixel screenshot** — a real screenshot is
renderer work and is not available from this server in v0.1.

## Implementation notes

- JSON-RPC is implemented manually on `std` + `serde_json`. The
  `rmcp` crate was considered and rejected: no `rmcp` version is in
  the local cargo cache, fetching it would pull a large dependency
  tree over the network under tight RAM with other agents building in
  parallel, and the needed surface (initialize / ping / tools/list /
  tools/call) is small enough to implement correctly by hand. No
  tokio either — `std::net` threads are enough for a localhost
  single-client server and keep the build light.
- Layout: `src/lib.rs` (state, JSON-RPC dispatch, all tools, both
  transports, tests), `src/context.rs` (Basic + Lua reference
  loaders + fallback cheat-sheets + GLB workflow text + the
  40-domain lists), `src/mods.rs` (mod detection, JSON-mod loading,
  base64 helper), `src/main.rs` (CLI: default stdio,
  `--http [ADDR]`, `--help`).

## Tests

```sh
CARGO_BUILD_JOBS=1 cargo test -p mcp-server
```

11 tests, all end-to-end against the in-process dispatcher (no network
dependency except the HTTP smoke test, which binds `127.0.0.1` on an
ephemeral port), **plus 6 mod tests + 4 pack tests + 5 context-loader
tests + 9 flooding/control tests + 8 Lua tests** (43 total):

1. `initialize_handshake_returns_server_info` — handshake values,
   `ping`, unknown-method error.
2. `tools_list_contains_all_required_tools` — all 27 tools listed,
   each with a JSON-Schema `inputSchema`.
3. `create_then_list_then_set_property` — create → list → rename /
   hide → `read_scene` reflects it; bad property / bad id error.
4. `move_object_and_set_physics` — move + physics fields + bad shape
   rejected.
5. `add_event_row_appears_in_scene` — row added, visible in scene.
6. `delete_object_requires_confirmation_gate` — refused without
   confirm and with `confirm: false`, succeeds with `confirm: true`,
   refusal logged in `get_errors`.
7. `run_play_test_is_marked_simulated` — tick advances,
   `live_physics: false`, positions unchanged.
7b. `run_play_test_with_injected_stepper_is_live_and_moves_a_body` —
   with a host-injected stepper the tool reports `live_physics: true`
   and moves a body; a stepper returning `false` falls back to
   simulated (`run_play_test_stepper_returning_false_falls_back_to_simulated`).
8. `snapshot_is_scene_state_not_pixels` — `format: "scene-state"`.
9. `import_glb_accepts_valid_and_rejects_invalid` — real 22-byte GLB
   fixture (12-byte header + 8-byte JSON chunk header + `{}`) accepted; bad magic,
   truncated, missing, and wrong-extension files rejected.
10. `import_model_handles_gltf_and_obj` — valid `.gltf` (with `asset`)
    and `.obj` accepted; asset-less glTF, geometry-less OBJ, and
    `.fbx` rejected.
11. `http_smoke_test_on_ephemeral_port` — `initialize` + `tools/list`
    + `GET /health` over real localhost HTTP.

Mod tests (separate count: **6**):

12. `mods_list_detects_mods_and_reports_native_disabled` — temp
    `mods/` + `scripts/` fixture: JSON pack, native pack, broken
    manifest (incompatible engine version → `scan_errors`), loose
    `.lua` script; native lists as disabled, others enabled.
13. `mods_enable_native_requires_confirm_and_warns` — native enable
    refused without confirm and with `confirm: false` (error carries
    the trusted-code warning), succeeds with `confirm: true` (warning
    in result); JSON mod enables without confirm.
14. `mods_disable_round_trip` — disable → enabled count drops,
    re-disable reports `already_disabled`, unknown mod errors.
15. `mods_load_json_mod_applies_objects_events_materials` — real JSON
    mod file (object + behaviour + material + event) loads: counts
    reported, object/event visible in scene, mod registered enabled;
    reloading collides on the object id and is refused.
16. `mods_load_json_mod_rejects_invalid` — incompatible engine
    version, `source: "native"` in a JSON mod, malformed JSON, missing
    file, non-object material: all rejected, nothing applied.
17. `mods_list_rescan_picks_up_new_mod` — plain `list_mods` does not
    rescan; `rescan: true` picks up a pack added after startup.

Pack tests (separate count: **4**):

18. `mods_install_pack_from_path_installs_and_registers` — real zip
    built in-test installs from a path: files land under
    `mods/<name>/`, entry registered and listed; second install
    without confirm refused, with `confirm: true` overwrites.
19. `mods_install_pack_from_base64` — same pack via base64 bytes
    installs; invalid base64, both args, and neither arg rejected.
20. `mods_install_pack_rejects_bad_packs` — non-zip bytes (no zip
    magic), manifest-less zip, incompatible engine version, and a
    path-traversal entry all rejected; traversal file never escapes.
21. `mods_install_pack_native_is_not_auto_enabled` — installed native
    pack lists as disabled; the opt-in gate still applies to
    `enable_mod` afterwards.

Context-loader tests (`src/context.rs`, **5**):

22. `fallback_when_no_candidates_exist` — empty candidate list returns
    the embedded cheat-sheet, marked as fallback, with a `Source:`
    header and the transpiler-verified keywords; it does not claim
    the unimplemented statements.
23. `explicit_override_path_is_used_and_labelled` — an explicit
    override path is loaded and labelled as the env override; a path
    candidate is loaded and labelled as a workspace file.
24. `glb_workflow_lists_all_40_domains_with_verification_split` —
    40 slugs = 25 locally verified + 15 card-only, no overlap or
    duplicates; workflow text mentions Dataset 1 + Dataset 2, 3,918,
    4,146, `import_glb`, `create_object`, `set_property`.
25. `lua_fallback_when_no_candidates_exist` — empty candidate list
    returns the embedded Lua cheat-sheet, marked as fallback, with a
    `Source:` header and all 20 engine globals
    (`create_object` … `get_bindings`) plus the verified property
    keys; 2D + 3D examples present; it states the Lua `import_glb`
    no-validation limit.
26. `lua_explicit_override_path_is_used_and_labelled` — an explicit
    `LUA_API_REF` path is loaded and labelled as the env override; a
    path candidate is loaded and labelled as a workspace file.

Flooding + control tests (`src/lib.rs`, **9**):

27. `context_and_control_tools_are_listed` — `tools/list` contains
    `get_basic_reference`, `get_lua_reference`, `run_lua`,
    `run_basic`, `create_script`, `get_glb_workflow`,
    `list_controls`, `bind_action`, `get_bindings`; count matches
    `tool_names()`.
28. `get_basic_reference_returns_reference_with_source_header` —
    non-empty reference starting with a `Source:` header, containing
    the Basic keywords; in this workspace the source is the
    scripting-crate file, not the fallback.
29. `get_glb_workflow_mentions_datasets_and_tools` — workflow mentions
    Dataset 1 + Dataset 2, 3,918, 4,146, `import_glb`,
    `create_object`, `set_property`; 40 domains, 25 local + 15
    card-only, 0 unverified.
30. `tool_descriptions_mention_basic` — descriptions of
    `create_object`, `add_event_row`, `set_property`, `set_physics`,
    `import_glb`, `run_play_test` all mention Basic; the
    `initialize` instructions name STANBEYOND Basic and
    `get_basic_reference`.
31. `list_controls_returns_keyboard_and_mouse` — devices are
    `keyboard-0` + `mouse-0`, active profile `Default`, jump has its
    Space binding.
32. `bind_action_adds_binding_and_get_bindings_reflects_it` — object
    form `{"key": "K"}` and string form `"Q"` both add (defaults
    kept); `get_bindings` reflects them; re-adding the same binding
    does not duplicate it.
33. `bind_action_rejects_invalid_action_and_input` — unknown action,
    empty key, wrong JSON type, unknown input shape, axis direction
    0, unknown `device_id`, device/input type mismatch, and missing
    input are all rejected; nothing is applied (jump keeps exactly
    its 3 defaults).
34. `bind_action_replace_semantics` — `replace: true` leaves exactly
    the one new binding; a later add appends an alternate; replace
    with a `device_id` keeps the device; other actions are untouched.
35. `get_bindings_rejects_unknown_profile` — unknown profile name is
    a readable error.

Lua flooding + execution tests (`src/lib.rs`, **8**):

36. `get_lua_reference_returns_reference_with_source_header` —
    non-empty reference starting with a `Source:` header, containing
    the engine globals; branch-aware: while `LUA-API.md` has not
    landed it asserts the marked fallback (`fallback: true`,
    `FALLBACK` in the text), otherwise the scripting-crate file.
37. `instructions_mention_lua_and_basic_and_descriptions_mention_lua` —
    `initialize` instructions name Lua + STANBEYOND Basic and point
    at `get_lua_reference`, `get_basic_reference`, `run_lua`,
    `run_basic`; the descriptions of `create_object`,
    `add_event_row`, `set_property`, `set_physics`, `import_glb`,
    `run_play_test`, `create_script` all mention Lua.
38. `run_lua_creates_and_moves_object` — a Lua snippet creates a
    sprite and moves it (`create_object` + `move_object` + `print`);
    the scene really changes (object listed, moved, log captured);
    a second run sees the first run's scene.
39. `run_lua_rejects_bad_syntax_and_leaves_scene_unchanged` — bad
    syntax, unknown kind, and empty code are all rejected with a
    `Lua error`; the seeded scene is untouched.
40. `run_lua_renumbers_duplicate_ids_on_nonempty_scene` — with
    `obj-1` already in the scene, a scripted `create_object` does
    NOT collide: the new object is `obj-2`, and the next MCP object
    is `obj-3`.
41. `run_basic_executes_end_to_end` — a Basic snippet
    (`CREATE` / `MOVE` / `PRINT` / `FOR`) runs: object created and
    moved, logs `Hero ready, 1, 2, 3`, `transpiled_lua` returned.
42. `run_basic_rejects_bad_basic_and_leaves_scene_unchanged` —
    unclosed `IF` and unknown `CREATE` kind are rejected with a
    `Basic error`; nothing is applied.
43. `create_script_validates_both_languages_and_rejects_bad` — good
    Lua and good Basic store (`script_count` 1, then 2) and are NOT
    executed against the live scene; bad Lua (syntax) and bad Basic
    (unclosed `IF`) are rejected per language; `python` as a
    language, a duplicate name, and empty name/code are rejected;
    capitalised `"Lua"` is accepted.
