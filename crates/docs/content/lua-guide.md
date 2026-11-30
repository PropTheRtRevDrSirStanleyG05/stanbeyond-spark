# Lua Guide — Scripting in Lua

Lua is a first-class scripting language in the engine, alongside
STANBEYOND Basic. Both run on the same engine, the same globals,
and the same scene. Write Lua directly in the script panel; the
script runs on a throwaway scene first when the panel validates it,
then on the live scene.

**Single source of truth:** the full Lua engine API reference is
`crates/scripting/LUA-API.md`, exposed as
`scripting::lua_reference()`. This docs crate re-exports it
(`docs::lua_reference()`) and never keeps a second copy. This page
is the short guided tour; the reference is the complete list. If
this page and the reference ever disagree, the reference wins and
this page is wrong — report it as a docs bug.

## Lua syntax essentials

Lua 5.4 (vendored via mlua). Local variables with `local`, tables
with `{}` and `..` to join strings, `for i = 1, 3 do … end`,
`if … then … else … end`, functions with `function name(args) …
return … end`. Comments start with `--`.

```lua-frag
local score = 0
score = score + 10
print("Score: " .. score)  -- captured into the engine log, never stdout
```

## Objects — create_object, move_object, set_property

```lua
local player = create_object("Player", "sprite", 0, 0, 0)
set_property(player, "asset", "sprites/player.png")
move_object("Player", 5, 0, 0)
local x = get_property("Player", "x")
print("player x is now:", x)
```

Object kinds: `"sprite"`, `"model"`, `"box"`, `"light"`,
`"camera"`, `"text"`. Object arguments take an id (`"obj-1"`) OR a
name (`"Player"`): the id wins, then the first object with that
name — keep names unique. `destroy_object`, `find_object`,
`list_objects`, and `object_count` round out the set; every one is
documented with its exact signature in the reference (§2).

## Property keys — set_property / get_property

The property keys are the whole game: position (`x`, `y`, `z`),
`rotation_x/y/z`, `scale_x/y/z`, `visible`, `name`, `asset`,
physics (`mass`, `friction`, `bounce`, `gravity`, `static`,
`physics_enabled`, `ccd`, `shape`), light (`light_type`,
`intensity`, `range`, `angle`, `shadows`, `colour`), and material
(`metallic`, `roughness`, `emissive`, `base_colour`). Aliases:
`mass_kg` for `mass`, `restitution` for `bounce`, `gravity_scale`
for `gravity`, `is_static` for `static`. Full table in the
reference (§3). `set_property` returns `false` (plus a log line)
for an unknown object or key instead of crashing.

## Movement — a helper function you can reuse

There is no built-in "move by" global: read the position, add the
step, write it back. This pattern is the whole of scripted
movement in v0.1.

```lua
local hero = create_object("Hero", "sprite", 0, 0, 0)
set_property(hero, "mass", 1.5)

local function move_by(id, dx, dy)
  local x = get_property(id, "x")
  local y = get_property(id, "y")
  move_object(id, x + dx, y + dy, 0)
end

move_by("Hero", 2, 0)
move_by("Hero", 0, 1)
print("hero at:", get_property("Hero", "x"), get_property("Hero", "y"))
```

## Physics, lighting, materials — set_property keys

Physics is automatic: the engine owns stepping (fixed timestep,
substeps, CCD). Scripts only set the per-object values. Lighting
is automatic the same way: pick the light type and intensity, the
engine owns shadows, falloff, and the PBR response.

```lua
local crate_obj = create_object("Crate", "box", 2, 0, 0)
set_property(crate_obj, "static", true)
set_property(crate_obj, "metallic", 0.9)
set_property(crate_obj, "roughness", 0.2)

local sun = create_object("Sun", "light", 5, 10, 5)
set_property(sun, "light_type", "directional")
set_property(sun, "intensity", 1.5)
set_property(sun, "shadows", true)

set_quality("raster")
print("quality:", get_quality())
```

Quality modes: `"auto"` (default — the engine picks the highest
tier the hardware supports), `"raster"`, `"raytraced"`,
`"pathtracing"`. `set_quality` returns `false` for an unknown mode.

## Screen-space drawing — rectangles, circles, lines, and cubic Bézier curves

Successful script runs can return bounded, temporary 2D drawing
commands. Coordinates are screen pixels from the top-left; the Android
viewport renderer displays them below opaque UI chrome and preserves
the order of mixed rectangles, circles, lines, and curves. The desktop
GPUI 2D/3D tabs also show a clipped 320×160 shapes-only preview, not a
scene render.
This is not an in-game frame callback.

```lua
draw_rect(12, 18, 80, 32, 0.1, 0.3, 0.8, 1.0)
draw_circle(150, 48, 22, 0.95, 0.35, 0.2, 1.0)
draw_line(12, 60, 92, 60, 2.0, 1.0, 0.8, 0.1, 1.0)
draw_cubic_bezier(12, 80, 32, 60, 52, 100, 72, 80, 2.0, 0.9, 0.3, 0.2, 1.0)
```

`draw_cubic_bezier` takes start point, two control points, end point,
stroke width, then linear RGBA. These commands have equivalent `DRAW
RECT`, `DRAW CIRCLE`, `DRAW LINE`, and `DRAW BEZIER` forms in
STANBEYOND Basic. The complete limits and Rust host API are in the
`LUA-API.md` draw-output section.

## Events — add_event_row

Visual scripting is dropdowns + checkboxes only: linear When / If /
Do rows, never a node graph. In Lua you register rows directly with
`add_event_row(when, condition, action, when_arg, condition_arg,
target, arg)`. The last four arguments are optional — pass `nil`
for the ones a row does not use.

```lua
local player = create_object("Player", "sprite", 0, 0, 0)
local coin = create_object("Coin1", "sprite", 2, 1, 0)
set_property(coin, "asset", "sprites/coin.png")

add_event_row("on_collision", "is_visible", "add_score",
  "Player,Coin1", "Coin1", nil, "10")
add_event_row("on_collision", "is_visible", "destroy_object",
  "Player,Coin1", "Coin1", "Coin1", nil)
print("events:", event_count())
```

Vocabulary (reference §7): `when` is `on_start`,
`on_collision`, `on_key_press`, `on_click`, or `every_frame`;
`condition` is `always`, `is_visible`, or
`score_greater_than`; `action` is `add_score`, `play_sound`,
`move_to`, `destroy_object`, or `set_property`. Values outside
this vocabulary are stored but have no runtime meaning in v0.1.

## Controls — bind_control

Eight actions, exactly these names: `move_up`, `move_down`,
`move_left`, `move_right`, `jump`, `interact`, `attack`, `pause`.
`bind_control` replaces all bindings for an action;
`bind_control_add` adds one more; `unbind_control` removes them;
`reset_controls` restores the defaults; `list_controls` logs them;
`get_bindings` returns them as a table.

```lua
bind_control("jump", "Space")
bind_control_add("jump", "Pad A")
print("jump is bound to", #get_bindings("jump"), "inputs")
reset_controls()
```

## GLB import — import_glb

```lua
local dragon = import_glb("models/dragon.glb", "Dragon Boss")
print("imported:", dragon)
```

v0.1 import is registration only: it does NOT parse or validate
the GLB — that is the importers crate's job. The name defaults to
the file stem when you do not pass one.

## What Lua does NOT have in v0.1

Do not call these names from a script — they are not globals and
the reference (§15) lists them so you do not waste time:

- `set_physics(...)`, `set_light(...)`, `set_material(...)` — use
  `set_property` with the keys above. (Basic HAS `SET PHYSICS` /
  `SET LIGHT` / `SET MATERIAL` statements; they transpile to
  `set_property` calls.)
- `import_model(...)` — MCP-only. Lua has `import_glb` only.
- `run_play_test(...)`, `read_scene(...)`, `get_score(...)`,
  `set_score(...)`, `add_score(...)` — no such Lua globals. Score
  exists only inside event rows; keep it in a Lua variable if a
  script needs the number.
- `play_sound(...)` at the top level — sound exists only as an
  event-row action, and there is no audio system in v0.1.
- Breakpoints / stepping / watches — v0.1 debug is readable
  errors (with line numbers) + `print` tracing + the opt-in
  every-line trace (`ScriptEngine::enable_trace`). The step-through
  debugger is being built for the script panel; this page will say
  so when it lands.

## Debugging a Lua script

- Read the error: Lua errors carry the failing line number.
- `print(...)` / `log(...)` — every argument is converted to text,
  joined with tabs, and appended to the engine log
  (`ScriptEngine::logs()`), never to stdout.
- Run the script on a throwaway scene first (the script panel and
  the MCP `create_script` tool both do this): a failed run leaves
  the live scene untouched.
