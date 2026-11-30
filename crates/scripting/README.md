# scripting — STANBEYOND Spark

Lua scripting (mlua, Lua 5.4 vendored) over an in-memory
`engine_core::Scene`, plus the **STANBEYOND Basic** dialect that
transpiles to Lua.

**Dual-language design — Lua is first-class.** You can code directly
in Lua **and** in STANBEYOND Basic; both are equal citizens. Lua
scripts run as-is on the mlua engine; Basic transpiles to Lua and
both share the same globals, the same scene, the same `scripts/`
auto-detection and hot-reload, and the same log. The full Lua API
reference is `LUA-API.md` in this crate (exposed as
`scripting::lua_reference()`), the mirror of `STANBEYOND-BASIC.md`
(`scripting::basic_reference()`). Every Lua call lists its Basic
equivalent where one exists, and a parity test asserts every
documented Lua global exists at runtime.

## Lua API (globals available to every script)

The complete reference is `LUA-API.md` — the single source of truth
for Lua (syntax essentials, all 24 globals, the full property-key
table, physics/light/material via `set_property`, quality, controls,
event rows, GLB import, the MCP-tool mapping, the 2D + 3D examples,
and the v0.1 debugging story). Summary of the globals:

```lua
local hero = create_object("hero", "sprite", 1, 2, 0)
-- kind: "sprite" | "model" | "box" | "light" | "camera" | "text"
-- returns the new object id, e.g. "obj-1"

move_object(hero, 10, 20, 0)          -- returns true, or false + a log line if the id is unknown
set_property(hero, "visible", false)  -- returns true/false
get_property(hero, "x")               -- returns the value, or nil for unknown id/key
destroy_object(hero)                  -- removes the object; returns true/false
find_object("hero")                   -- returns the id for a name, or nil
list_objects()                        -- { "obj-1", "obj-2", ... }
object_count()                        -- number of objects
add_event_row("on_collision", "is_visible", "add_score", "Player,Coin", "Coin", nil, "10")
event_count()                         -- number of event rows
import_glb("models/dragon.glb", "Dragon Boss")  -- registers a GLB as a model; returns its id
set_quality("raytraced")              -- "auto" | "raster" | "raytraced" | "pathtracing"; true/false
get_quality()                         -- "auto" | "raster" | "ray_traced" | "full_path_tracing"
bind_control("jump", "Space")         -- remap: replaces all jump bindings; true/false
bind_control_add("jump", "Pad A")     -- add one more binding, keeping the rest
unbind_control("jump")                -- remove all jump bindings
reset_controls()                      -- restore the default bindings
list_controls()                       -- logs one line per action; returns the action count
get_bindings("jump")                  -- { "Space", "Pad A", "Touch VirtualJump" }, or nil
print("hello", 42)                    -- captured into the engine log, not stdout
log("same as print")
```

Object arguments take an **id or a name**: `move_object("hero", …)`
works the same as `move_object(hero, …)` — the engine tries the id
first, then the first object with that name (keep names unique).

`set_property` / `get_property` keys: `x`, `y`, `z`, `rotation_x`,
`rotation_y`, `rotation_z`, `scale_x`, `scale_y`, `scale_z`,
`visible`, `name`, `asset`, plus read-only `id` and `kind` for
`get_property` — and the physics keys (`mass`, `friction`, `bounce`,
`gravity`, `static`, `physics_enabled`, `ccd`, `shape`), light keys
(`light_type`, `intensity`, `range`, `angle`, `shadows`, `colour`),
and material keys (`metallic`, `roughness`, `emissive_strength`,
`base_colour`). Aliases are accepted (`mass_kg` = `mass`,
`restitution` = `bounce`, `gravity_scale` = `gravity`,
`is_static` = `static`, `color` = `colour`). Setting a light key
on an object that has no light gives it a light; `colour` means the
light colour on a lit object, otherwise the material base colour.
`get_property` returns `nil` for light keys on an object with no
light.

### Rust API

```rust
use scripting::ScriptEngine;

let engine = ScriptEngine::new()?;

// One entry per language: Lua runs as-is, Basic transpiles first.
engine.run_lua(r#"create_object("coin", "sprite", 2, 1, 0)"#)?;
engine.run_basic("LET hero = CREATE SPRITE \"hero\"\nMOVE hero, 10, 20")?;
let scene = engine.scene();          // clone of the live scene
let logs = engine.logs();            // captured print/log output
let controls = engine.controls();    // active BindingProfile (clone)
let drawings = engine.draw_commands(); // transient renderer-neutral output

engine.load_source("function add(a, b) return a + b end")?;
let sum: i64 = engine.call_function("add", (40, 2))?;
```

`run_lua` is the named entry for `load_source` (same call, same
engine); `run_basic` is `transpile` + `load_source` in one call.
`ScriptEngine::with_scene(scene)` operates on an existing scene.
Unknown object ids return `false` (and log a warning) instead of
crashing the script; an unknown object kind is a Lua error.

### Drawing output during native editor Play

The opt-in native `PlaySession::new_with_script` lifecycle runs Lua or
STANBEYOND Basic `on_start()` once and then `on_update(dt)` after each
physics tick. Its validated drawing commands are capped at 128 per callback
and preserve Lua/Basic emission order. The desktop editor drains startup
output and replaces the bounded GPUI shapes-only preview with each callback's
latest output while scripted Play is active; manual script-run output remains
separate and returns when Play stops. A failed update rolls back and clears
that callback's drawing output. This preview is not a full scene renderer,
and the scripted editor Play route is not wired to Android or Web/WASM.
Ordinary `PlaySession::new` remains physics-only.

Every engine execution entry point gives Lua code a fresh 5,000,000
VM-instruction budget and the Lua state is capped at 64 MiB. These
limits apply equally to Lua and transpiled Basic, including debugger
runs and watch expressions. Lua's `debug` library is retained only in
the host registry for debugger inspection; scripts cannot access it,
`package`/`require`, `coroutine`, `dofile`, or `loadfile`. Lua `io` and
`os` are not loaded.
The instruction budget is not a wall-clock deadline while a built-in C
function is running.

### Running and debugging

- **Run:** `run_lua` / `run_basic` on strings; files go through
  `ScriptLoader` (`scripts/`, `.lua` as-is / `.sb` transpiled /
  `.wasm` sandboxed, hot-reloadable — see below).
- **Errors are readable:** a Lua error names the line and the problem
  (`…:3: syntax error …`); a Basic error names the Basic source line
  (`Basic error on line 3: …`). Unknown ids return `false` + a log
  line instead of erroring.
- **Debug (v0.1 finish phase): readable errors + `print` tracing +
  an opt-in line trace + a step-through debugger (Stanley 2026-11-27,
  binding — overrides the earlier no-breakpoints plan).**
  `engine.enable_trace()` enables an every-line trace for each bounded
  execution; `engine.disable_trace()` turns it off without replacing
  the instruction budget. The trace is verbose (a loop body logs once
  per iteration), so use it on small scripts. The debugger adds breakpoints, step
  over/into/out, continue/stop, watches, locals, call stack, for Lua
  AND Basic (Basic breakpoints map to Basic lines). Status: being
  built in the finish phase; a breakpoint counts as working only when
  a test proves it actually stops execution. Full story:
  `LUA-API.md` §12.

## STANBEYOND Basic

A small BlitzBasic (Blitz3D-style) **inspired** dialect — not a clone —
that transpiles to Lua. Keywords are case-insensitive; identifiers and
string literals keep their case.

```basic
REM Create a hero and move it
LET hero = CREATE SPRITE "hero"
MOVE hero, 10, 20
PRINT "Hero ready"

FOR i = 1 TO 3
  PRINT i
NEXT

IF score >= 10 THEN
  PRINT "You win!"
ELSE
  PRINT "Keep going"
ENDIF
```

### Reference

The full reference is `STANBEYOND-BASIC.md` in this crate — the
single source of truth (see "Flooding contract" below). Its Lua
companion is `LUA-API.md` (`scripting::lua_reference()`); Lua and
Basic are both first-class, and every Basic statement maps to the
Lua global it transpiles to. Summary:

| Statement | Meaning |
|---|---|
| `REM text` / `; text` | Comment |
| `PRINT "text"` | `print("text")` |
| `PRINT "Score: "; score` | `print("Score: ", score)` — `;` separates items |
| `LET x = 5` / `x = 5` | Assignment |
| `TRUE` / `FALSE` | Boolean literals, usable in any expression |
| `IF cond THEN ... ELSEIF ... ELSE ... ENDIF` | `if ... then ... elseif ... else ... end` |
| `FOR i = 1 TO 10 [STEP 2] ... NEXT` | `for i = 1, 10[, 2] do ... end` |
| `WHILE cond ... WEND` | `while cond do ... end` |
| `FUNCTION add(a, b) ... RETURN a + b ... ENDFUNCTION` | `function add(a, b) ... return a + b ... end` (top level only, no nesting) |
| `CREATE SPRITE "name"[, "asset", x, y[, z]]` | Sprite, optional asset + position |
| `CREATE MODEL "name"[, "asset", x, y, z]` | Model, optional asset + position |
| `CREATE BOX "name"[, x, y, z]` / `CREATE CAMERA "name"` / `CREATE TEXT "name"` | Same, other kinds |
| `CREATE LIGHT "name"[, TYPE, intensity]` | Light; type `DIRECTIONAL` / `POINT` / `SPOT` / `AMBIENT` / `HEMISPHERE` |
| `MOVE hero, 10, 20` / `MOVE "Player", 10, 5` | `move_object(hero, 10, 20, 0)` — id variable or `"Name"` |
| `SET hero, "visible", true` | `set_property(hero, "visible", true)` |
| `SET PHYSICS "Player", "mass", 2.0` | Physics keys: `mass`, `friction`, `bounce`, `gravity`, `static`, `enabled`, `ccd`, `shape` (bare form `SET PHYSICS hero, MASS 2.5` also works) |
| `SET LIGHT "Lamp", "range", 10` | Light keys: `light_type`, `intensity`, `range`, `angle`, `shadows`, `colour` (`"r, g, b"`) |
| `SET MATERIAL "Crate", "metallic", 0.9` | Material keys: `metallic`, `roughness`, `emissive`, `base_colour` |
| `SET QUALITY RAYTRACED` | `set_quality("ray_traced")` — `AUTO` / `RASTER` / `RAYTRACED` / `PATHTRACING` (unknown mode is a transpiler error) |
| `DESTROY "Coin"` / `DESTROY hero` | `destroy_object(...)` |
| `IMPORT GLB "path"[, "name"]` | `import_glb(...)` — registers the GLB as a model (name defaults to the file stem); does not parse the GLB |
| `ON START` / `ON COLLISION "a", "b"` / `ON KEY "Space"` / `ON CLICK "obj"` / `EVERY FRAME` ... `ENDON` | Event block — emits `add_event_row(...)` per action (see below) |
| `ADD SCORE 10` / `PLAY SOUND "name"` / `MOVE` / `DESTROY` / `SET` (inside `ON` only) | Event actions; the block's `IF` sets the condition (`VISIBLE "obj"`, `SCORE > n`, `ALWAYS`; default `ALWAYS`) |
| `BIND "jump", "Space"` | `bind_control(...)` — remap: replaces ALL bindings for the action |
| `BIND ADD "jump", "Pad A"` | `bind_control_add(...)` — adds one binding, keeps the rest |
| `UNBIND "jump"` | `unbind_control(...)` — removes all bindings for the action |
| `RESET CONTROLS` / `LIST CONTROLS` | `reset_controls()` / `list_controls()` |
| `STOP` / `END` | Ends the script (`do return end`) |

Conditions translate Basic operators to Lua: `=` → `==`, `<>` → `~=`,
`AND` / `OR` / `NOT` → `and` / `or` / `not`. String literals are
left untouched (`IF name = "a=b" THEN` works). On non-`PRINT` lines a
`;` outside a string starts a comment.

Event blocks have one rule worth remembering: inside `ON ... ENDON`,
`IF` is an event condition, not a Lua `if` — one condition per block,
no `ELSE`, no nesting, and only the five actions above are allowed.
`PLAY SOUND` outside a block is an error. The opt-in native-audio
route currently dispatches only enabled `ON START` rows with the
`ALWAYS` condition and a built-in preset argument (`jump`, `coin`,
`explosion`, or `hit`); it does not decode file paths or dispatch
other triggers. See `STANBEYOND-BASIC.md` and `LUA-API.md` for both
language forms.

### Flooding contract (binding)

`STANBEYOND-BASIC.md` is loaded, whole, into the in-app chat system
prompt, the MCP server context (`get_basic_reference` tool + server
instructions + tool descriptions for `create_object`, `add_event_row`,
`set_property`, `set_physics`, `import_glb`, `run_play_test`), and
the 3D Modeling Tab context. Single source of truth:

```rust
use scripting::basic_reference;

let reference: &'static str = basic_reference(); // include_str! of STANBEYOND-BASIC.md
```

The chat and MCP load that function (or the file at runtime as a
fallback) — never a paraphrase, never a second copy. The reference
matches the transpiler exactly: a test extracts every ```basic
example from the file, transpiles each, and runs each in a fresh
`ScriptEngine` (see `engine::tests::doc_basic_examples_transpile_and_run`).

### Controls

The eight bindable actions (exactly the names from
`input::BindingProfile::defaults`): `move_up`, `move_down`,
`move_left`, `move_right`, `jump`, `interact`, `attack`, `pause`.
Defaults: move keys `W`/`A`/`S`/`D` + arrows + left stick,
`jump` = `Space` / `Pad A` / `Touch VirtualJump`,
`interact` = `E` / `Pad X` / `Touch VirtualInteract`,
`attack` = `Mouse Left` / `Pad B`,
`pause` = `Escape` / `P` / `Pad Start`. Input names: keyboard keys
by name (`"Space"`), `"Pad <button>"`, `"Pad <axis> +"` /
`"Pad <axis> -"`, `"Mouse <button>"`, `"Touch <gesture>"`.
An unknown action is rejected (`bind_control` returns false and
logs it). Read the live profile from Rust with
`ScriptEngine::controls()`.

### Transpiler API

```rust
use scripting::basic::transpile;

let lua = transpile("PRINT \"hello\"")?; // -> "print(\"hello\")"
```

`transpile` is pure string → string and reports errors with a line
number (`BasicError { line, message }`) for unmatched `ENDIF` /
`NEXT` / `WEND`, unclosed blocks, or malformed statements.

## scripts/ folder — mods from day one

Drop scripts in a `scripts/` folder — in the engine install or
per-project (`<project>/scripts/`) — and they are auto-detected on
startup and live (see `refresh` below). The demo folder
`crates/scripting/scripts/` shows the layout:

```text
scripts/
  hello.lua                 -- Lua, runs as-is, hot-reloadable
  counter.sb                -- STANBEYOND Basic (.sb), transpiled to Lua, then run
  counter.manifest.json     -- optional manifest for counter.sb (same stem)
  demo.wasm                 -- sandboxed WASI plugin (real binary, built from WAT)
  demo.manifest.json        -- manifest for demo.wasm (source "wasm", library "demo.wasm")
  levels/
    intro.lua               -- subfolders are scanned recursively
```

- **Extensions:** `.lua` → Lua, `.sb` → STANBEYOND Basic,
  `.wasm` → sandboxed WASI plugin. `.sb` is the one documented
  Basic extension; `.bas` is not accepted. (Note:
  engine-core's `mods.rs` doc comment says `.basic`; the loader
  documents and accepts `.sb` — one extension, no aliasing.)
- **Load order:** alphabetical by relative path (`counter.sb` before
  `hello.lua`, `levels/intro.lua` after both). Rename files to
  control order — there is no priority file in v0.1.
- **Manifest (optional):** `<stem>.manifest.json` next to the script,
  using the shared `engine_core::mods::ModManifest` shape. The
  `source` must match the file: `"lua"` for `.lua`, `"basic"` for
  `.sb`, `"wasm"` for `.wasm` (a wasm manifest must also declare
  `"library": "<file>.wasm"`). See the example below.
- **Enable/disable:** per script, from the manifest's `enabled`
  (default true) or at runtime with
  `ScriptLoader::set_enabled("hero", false)` — the editor checkbox.
  A disabled script is listed but never run.
- **Same execution path:** Lua/Basic/Wasm run through the same
  `ScriptEngine` and the same scene — Basic is transpiled to Lua
  first, Wasm is instantiated in the sandbox. No separate path, no
  extra privilege for any of them.
- **Live detection (polling in v0.1):** the editor calls
  `ScriptLoader::refresh()` on a timer or on focus and gets the
  added / removed / modified scripts since the last scan. A
  `notify`-based file watcher can replace the poll later without
  changing the loader API.

```rust
use scripting::{ScriptEngine, ScriptLoader};

let mut loader = ScriptLoader::new("scripts");
loader.discover()?;                       // scan; sorted load order
for entry in loader.entries() {
    println!("{} ({:?}) enabled={}", entry.display_name(), entry.language, entry.enabled);
}
let engine = ScriptEngine::new()?;
let results = loader.run_all(&engine);   // one failure never stops the rest
for r in &results {
    println!("{}: {:?}", r.name, r.outcome);
}
let changes = loader.refresh()?;         // live: added / removed / modified
```

### Hot-reload (Lua / Basic / Wasm)

`.lua`, `.sb` and `.wasm` are all hot-reloadable
(`ModSource::is_hot_reloadable()`). Two entry points:

```rust
let reloaded = loader.reload_changed(&engine);  // re-scan + re-run only what changed
let one = loader.reload_script(&engine, "mover")?;  // re-run one script by name/path
```

The contract, stated plainly so nobody is surprised:

- **Reload is re-execution, not undo.** The file runs again in the
  SAME engine state (same Lua globals, same scene, same Wasm
  scene). Functions are redefined, top-level code runs again — a
  `create_object` at the top level creates a *second* object.
  Scripts should be written idempotently (guard one-time setup
  with `if not _G.my_mod_loaded then ... end`, or operate on
  objects by id instead of re-creating them).
- **Change detection is by file bytes**, not mtime: `reload_changed`
  compares the file's current bytes with what last ran, so it never
  misses an edit and never re-runs an unchanged file.
- **Disabled / incompatible scripts are skipped** on reload, and a
  script that failed its last run is retried on the next reload
  check.
- **Removed scripts have no unload hook in v0.1** — their Lua
  definitions stay in the engine state. Removal is reported by
  `refresh()`.
- **Wasm reload** re-instantiates the plugin and runs `on_start`
  again, under the same name.

## WASM plugins (wasmtime)

**Runtime choice: wasmtime 51 (Apache-2.0) + wasmtime-wasi 51
(Apache-2.0) for WASI preview 1.** Both licences are permissive
(MIT/BSD/Apache family) and satisfy the standing rule of most
permissively licensed dependencies. No C# assemblies, no Python
mods, no macOS target anywhere. WASI preview 2 (component model)
is NOT wired up in v0.1 — `wasmtime_wasi::p2` needs a
component-model linker, while v0.1 uses the core linker; p2 is the
planned upgrade path.

One `.wasm` binary runs on Windows, Linux and HTML (via a wasmtime
build for that target), with no trust warning like DLLs — a plugin
can only do what the host explicitly offers.

### What the sandbox can do (tested)

- `create_object` / `move_object` / `set_property_*` /
  `get_property_*` / `object_count` / `log` via the `env` host
  functions — the same engine API as Lua, adapted to the Wasm
  boundary (object handles are 0-based indices, properties are
  typed calls). The plugin shares the engine's scene with Lua, so
  a Lua-created object is visible to Wasm and vice versa.
- `on_start()` runs on load and on every hot-reload; any other
  exported `() -> ()` function runs via
  `ScriptEngine::call_wasm("plugin", "update")`.
- WASI preview 1 `fd_write` to inherited stdout/stderr, and clocks.
- Fuel metering: every plugin call gets a 200,000,000-fuel budget;
  an infinite loop traps with "all fuel consumed" instead of
  hanging the engine.

### What it cannot do (not claimed, not tested)

- Filesystem or network access: the WASI context is built with
  **no preopened directories, no env vars, no args**, so
  `path_open` and friends fail inside the sandbox (tested).
- No renderer/physics access, no event-row registration, no
  callbacks into Lua, no per-plugin permission system yet (every
  plugin gets the same `env` API).

### Guest contract

- The module **should export a linear memory named `"memory"`**.
  Host functions read guest strings from it; without the export
  (or with an out-of-bounds pointer) the call returns its failure
  sentinel instead of trapping.
- It **may export `on_start()`** (`() -> ()`), called on load and
  on hot-reload.
- Host functions live in module `"env"`; strings are
  `(ptr, len)` into guest memory:

```text
create_object(name_ptr, name_len, kind_ptr, kind_len, x, y, z) -> i32
    object index, or -1 for an unknown kind
move_object(index, x, y, z) -> i32                        (1 ok, 0 unknown)
set_property_number(index, key_ptr, key_len, value) -> i32
set_property_bool(index, key_ptr, key_len, value) -> i32
set_property_string(index, key_ptr, key_len, val_ptr, val_len) -> i32
get_property_number(index, key_ptr, key_len) -> f64       (NaN if missing)
get_property_bool(index, key_ptr, key_len) -> i32         (1/0, -1 if missing)
get_property_string(index, key_ptr, key_len, buf_ptr, buf_cap) -> i32
    (bytes written, -1 if missing/not text, -2 if buffer too small)
object_count() -> i32
log(ptr, len)
```

```rust
let engine = ScriptEngine::new()?;
engine.load_wasm("demo", &std::fs::read("scripts/demo.wasm")?)?;
engine.call_wasm("demo", "update")?;
println!("{:?}", engine.wasm_plugin_names());  // ["demo"]
```

### Manifest examples

```json
// counter.manifest.json — Basic script
{
  "name": "Counter Demo",
  "version": "1.0.0",
  "engine_version": "0.1.0",
  "kind": "script",
  "source": "basic",
  "description": "Creates a box and counts to three.",
  "enabled": true
}

// demo.manifest.json — Wasm plugin (library is required for wasm)
{
  "name": "Demo Wasm",
  "version": "1.0.0",
  "engine_version": "0.1.0",
  "kind": "script",
  "source": "wasm",
  "library": "demo.wasm"
}
```

The manifest's `name`/`version` are what the editor shows.
`engine_version` must match the engine's major.minor (`0.1`
today); a mismatch, a wrong `kind`/`source`, or malformed JSON
fails cleanly — the script stays listed with the reason and never
runs.

## Tests

`cargo test -p scripting` — **108 tests pass**. Transpiler unit tests (every statement
in the reference table above, plus error cases), engine unit tests
(name-or-id resolution, physics/light/material properties,
event-row registration, destroy/import, quality, controls,
functions, and the doc-example harness that transpiles + runs every
```basic block in `STANBEYOND-BASIC.md`), one integration test
that transpiles a Basic program and runs the Lua output through the
real mlua engine, script-loader tests (discovery + sorting,
Basic/Lua/Wasm runs through the same engine, disabled / incompatible /
malformed-manifest handling, `run_all` continuing after a failure,
`refresh` change detection, hot-reload tests, and the checked-in
demo scripts), and Wasm tests (shared scene, exported calls,
reload, WASI `fd_write`, filesystem denial, fuel trap, bad
imports, missing memory export / out-of-bounds sentinels, unknown
kind). New in this change, all in `engine::tests`:

- `lua_api_parity_with_reference` — extracts the ```lua-api-list
  block from `LUA-API.md` (24 names) and asserts every name is a
  non-nil Lua global in a live engine.
- `doc_lua_examples_run_end_to_end` — runs the two ```lua examples
  in `LUA-API.md` (§13 2D platformer, §14 3D scene) in fresh engines
  and asserts on the resulting scenes (object/event counts, physics,
  light/material values, ray-traced quality).
- `run_lua_and_run_basic_entries` — `run_lua` / `run_basic` on a
  string each, plus the file form through `ScriptLoader`
  (`.lua` as-is, `.sb` transpiled).
- `lua_and_basic_errors_name_the_line` — Lua errors carry the
  failing line (`:3:`), Basic errors the Basic line (`line 3`).
- `line_trace_logs_each_executed_line` — `enable_trace` logs
  `trace: line N` per executed line; `disable_trace` stops it.
- `lua_and_basic_emit_identical_draw_commands_and_respect_the_limit` —
  both languages share the bounded rectangle/line command buffer.

Test counts are reported separately per area in the delivery report:
transpiler, engine, loader (incl. hot-reload), Wasm, Basic-reference
(doc examples), controls, quality, and Lua-reference (parity +
doc examples + entries + debug).
