# Lua API — STANBEYOND Spark (v0.1)

**Status:** v0.1 — complete. The scripting crate owns this document.

Lua is a **first-class** scripting language in STANBEYOND Spark,
alongside STANBEYOND Basic. Both are equal citizens: you can
code directly in Lua **and** in STANBEYOND Basic. Basic transpiles to
Lua (`crates/scripting/src/basic.rs`) and both run on the same mlua
engine (`crates/scripting/src/engine.rs`), over the same in-memory
scene, with the same globals, the same `scripts/` auto-detection and
hot-reload, and the same log. Neither language is a wrapper around
the other at runtime — Basic is a transpiler input, Lua is the
runtime language, and Lua scripts run as-is.

The companion reference is `STANBEYOND-BASIC.md` (the Basic
language reference). Every Lua call below lists its Basic equivalent
where one exists.

## Single source of truth

This file is exposed to other crates as
`scripting::lua_reference()` (`src/lib.rs`, `include_str!` of this
file) — the mirror of `basic_reference()` for
`STANBEYOND-BASIC.md`. The in-app chat system prompt, the MCP server
context and the 3D Modeling Tab context load those functions, never a
paraphrase and never a second copy.

## The rule this document follows

Every function documented here **exists as a real Lua global** in
`ScriptEngine::register_globals` (`src/engine.rs`). If a function is
not in the engine, it is not in this document — it is listed in
§15 ("What Lua does NOT have in v0.1") instead. A test enforces
this: it extracts the API list below and asserts every name is a
non-nil global at runtime (see §16).

## API list (machine-checked)

The parity test reads exactly this fenced block — one global per
line, no signatures, no extra words — and checks each name exists
in a live engine. Keep it in sync with `register_globals`.

```lua-api-list
create_object
move_object
draw_rect
draw_circle
draw_line
draw_cubic_bezier
set_property
get_property
destroy_object
find_object
list_objects
object_count
add_event_row
event_count
import_glb
set_quality
get_quality
bind_control
bind_control_add
unbind_control
reset_controls
list_controls
get_bindings
print
log
```

That is 24 globals. `print` and `log` are the same captured-output
function (the engine replaces Lua's built-in `print`).

## 1. Lua syntax essentials (Lua 5.4, vendored via mlua)

Lua is the runtime language, so everything below is plain Lua 5.4 —
no engine-specific syntax. The standard `math`, `string` and `table`
libraries are available. `print` / `log` are captured into the
engine log (see §9), not written to stdout.

```lua-frag
-- Comments start with --
local score = 0            -- local variable (prefer locals)
score = score + 10         -- assignment; there is no += in Lua
local name = "Player"      -- strings use double (or single) quotes
local alive = true         -- booleans: true / false (never TRUE/FALSE)
local nothing = nil        -- nil = absent; a missing value is nil

-- Tables: the only compound type. Arrays are 1-based.
local coins = { "Coin1", "Coin2", "Coin3" }
print(#coins)              -- 3 (length operator)
print(coins[1])            -- "Coin1" (first element is [1], not [0])
local pos = { x = 10, y = 5 }   -- map-style table
print(pos.x)               -- 10 (pos.x is pos["x"])

-- Functions
local function add(a, b)
  return a + b
end
print(add(2, 3))           -- 5

-- Control flow
if score > 10 then
  print("You win!")
elseif score > 0 then
  print("Keep going")
else
  print("No score yet")
end

for i = 1, 3 do             -- numeric for: i = 1, 2, 3
  print(i)
end

for i, coin in ipairs(coins) do   -- iterate an array table
  print(i, coin)
end

local lives = 3
while lives > 0 do
  lives = lives - 1
end

-- Operators: == equals, ~= not-equals, < > <= >=,
-- and / or / not (words, not && || !), .. concatenates strings
local label = "Score: " .. score     -- "Score: 10"
```

Gotchas for Basic programmers: tables start at index 1; `=` assigns
and `==` compares; `~=` is "not equals"; there is no `+=`, `++` or
`<>`; `TRUE`/`FALSE` are not Lua — write `true`/`false`; a function
must be defined before it is called at the top level.

## 2. Objects — 2D and 3D

### `create_object(name, kind, x, y, z)` -> id (string)

Creates an object and returns its id, e.g. `"obj-1"`. Ids are
assigned in creation order (`obj-1`, `obj-2`, …) and never reused
within one engine.

```lua-frag
local hero = create_object("Player", "sprite", 0, 0, 0)
local tree = create_object("Oak Tree", "model", -3, 0, -2)
local crate = create_object("Crate", "box", 2, 1, 0)
local sun = create_object("Sun", "light", 0, 5, 0)
local cam = create_object("Main Camera", "camera", 0, 3, 8)
local label = create_object("Title", "text", 0, 0, 0)
```

Kinds: `"sprite"` (2D; z is always forced to 0), `"model"` (3D),
`"box"` (3D), `"light"`, `"camera"`, `"text"`. Aliases are accepted:
`"sprite2d"`, `"model3d"`, `"box3d"`. An unknown kind is a Lua
error — the script stops with a readable message (see §12).

Basic equivalent: `CREATE SPRITE "Player"` / `CREATE MODEL "Oak Tree",
"models/oak.glb", -3, 0, -2` / `CREATE BOX "Crate", 2, 1, 0` /
`CREATE LIGHT "Sun", DIRECTIONAL, 1.5` / `CREATE CAMERA "name"` /
`CREATE TEXT "name"`.

### `move_object(id_or_name, x, y, z)` -> boolean

Moves an object to an absolute position. Returns `true`, or `false`
(plus a log line `move_object: unknown object id ...`) when the
object does not exist — never an error.

```lua-frag
move_object(hero, 10, 20, 0)      -- by id variable
move_object("Player", 10, 5, 0)   -- by name (same object)
```

Object arguments take an **id or a name** everywhere in this API:
the engine tries the id first, then the first object with that name
(keep names unique). Basic equivalent: `MOVE hero, 10, 20` /
`MOVE "Player", 10, 5`.

### `set_property(id_or_name, key, value)` -> boolean

Sets one property (see §3 for the full key list). Returns `true`,
or `false` (plus a log line) for an unknown object or an unknown
key / wrong value type.

```lua-frag
set_property(hero, "visible", false)
set_property(hero, "scale_x", 2.5)
set_property(hero, "asset", "sprites/player.png")
```

Basic equivalent: `SET "Player", "visible", TRUE` (and
`SET PHYSICS` / `SET LIGHT` / `SET MATERIAL` for the grouped keys,
§§4–5).

### `get_property(id_or_name, key)` -> value | nil

Reads one property. Returns `nil` for an unknown object, an unknown
key, or a key the object does not have (e.g. a light key on an
object with no light, or `asset` when none is set).

```lua-frag
local x = get_property(hero, "x")          -- number
local visible = get_property(hero, "visible") -- boolean
local kind = get_property(hero, "kind")     -- "sprite" (read-only)
local missing = get_property("Nope", "x")  -- nil
```

There is no Basic equivalent for reading a property back into a
variable (Basic `SET` is write-only); use Lua when you need to read.

### `destroy_object(id_or_name)` -> boolean

Removes the object. Returns `true`, or `false` (plus a log line)
for an unknown object. Basic equivalent: `DESTROY "Coin"` /
`DESTROY hero`.

### `find_object(name)` -> id | nil

Returns the id of the first object with that name (an id also works
as the lookup), or `nil` when nothing matches.

```lua-frag
local id = find_object("Player")   -- "obj-1"
local nope = find_object("Nope")   -- nil
if id ~= nil then move_object(id, 0, 0, 0) end
```

### `list_objects()` -> table of ids

Returns an array table of every object id, in creation order:
`{ "obj-1", "obj-2", … }`.

```lua-frag
for i, id in ipairs(list_objects()) do
  print(i, id, get_property(id, "name"))
end
```

### `object_count()` -> number

Returns the number of objects in the scene.

## 3. Property keys (`set_property` / `get_property`)

One key namespace for everything — there are **no** separate
`set_physics`, `set_light` or `set_material` Lua globals in v0.1;
physics, light and material are all keys of `set_property`
(§§4–5 show them grouped). Aliases are accepted and read back
under either name.

| Key | Type | Notes |
|---|---|---|
| `x`, `y`, `z` | number | Position. A sprite's `z` stays 0. |
| `rotation_x`, `rotation_y`, `rotation_z` | number | Rotation (degrees). |
| `scale_x`, `scale_y`, `scale_z` | number | Scale. |
| `visible` | boolean | |
| `name` | string | Renames the object (keep names unique). |
| `asset` | string | Asset path, e.g. `"sprites/player.png"`. `nil` until set. |
| `id` | string | **Read-only** (`get_property` only). |
| `kind` | string | **Read-only** (`get_property` only): `"sprite"`, `"model"`, `"box"`, `"light"`, `"camera"`, `"text"`. |
| `mass` / `mass_kg` | number | Physics: mass in kg. |
| `friction` | number | Physics: friction. |
| `bounce` / `restitution` | number | Physics: bounciness. |
| `gravity` / `gravity_scale` | number | Physics: gravity scale, 1.0 = normal. |
| `physics_enabled` / `enabled` | boolean | Physics: participates in physics at all. |
| `is_static` / `static` | boolean | Physics: never moves. |
| `ccd` | boolean | Physics: continuous collision detection. |
| `shape` | string | Physics: `"sphere"`, `"box"`, `"capsule"`, `"mesh"`, `"plane"`. |
| `light_type` / `type` | string | Light: `"directional"`, `"point"`, `"spot"`, `"ambient"`, `"hemisphere"`. |
| `intensity` | number | Light: brightness. |
| `range` | number | Light: falloff range. |
| `angle` / `angle_deg` | number | Light: spot cone, degrees. |
| `shadows` | boolean | Light: casts shadows. |
| `light_colour` / `light_color` | string | Light colour as `"r, g, b"`, 0.0–1.0 each. |
| `colour` / `color` | string | `"r, g, b"`. Light colour on an object that has a light, otherwise the material base colour. |
| `metallic` | number | Material: 0.0–1.0. |
| `roughness` | number | Material: 0.0–1.0. |
| `emissive_strength` / `emissive` | number | Material: glow strength. |
| `base_colour` / `base_color` | string | Material base colour as `"r, g, b"`. |

Setting a light key on an object that has no light gives it a
light. Setting a wrong-typed value (e.g. a string for `mass`) returns
`false` and changes nothing.

## 4. Physics (automatic — the engine owns stepping)

Physics is configured per object through `set_property` keys (§3);
there is no separate `set_physics` Lua function. The engine steps
physics itself — scripts only describe the bodies.

```lua-frag
local player = create_object("Player", "sprite", 0, 0, 0)
set_property(player, "mass", 2.0)
set_property(player, "friction", 0.5)
set_property(player, "bounce", 0.2)
set_property(player, "gravity", 1.0)

local crate = create_object("Crate", "box", 2, 1, 0)
set_property(crate, "static", true)      -- alias of is_static
set_property(crate, "shape", "box")
set_property(crate, "ccd", true)
```

Basic equivalents: `SET PHYSICS "Player", "mass", 2.0` (also
`friction`, `bounce`, `gravity`, `static`, `enabled`, `ccd`,
`shape`); the bare form `SET PHYSICS hero, MASS 2.5` also works.
The MCP tool `set_physics` is the same fields over MCP (§10).

## 5. Lighting and materials (automatic — the engine owns shadows / falloff / PBR)

Lights and materials are also `set_property` keys (§3). A
`create_object(…, "light", …)` starts as a point light
(intensity 1.0, range 10.0); change its type with `light_type`.

```lua-frag
local lamp = create_object("Lamp", "light", 0, 3, 0)
set_property(lamp, "light_type", "point")
set_property(lamp, "intensity", 2.0)
set_property(lamp, "range", 10)
set_property(lamp, "colour", "1.0, 0.9, 0.7")  -- "r, g, b" string
set_property(lamp, "shadows", true)

local crate = create_object("Crate", "box", 2, 1, 0)
set_property(crate, "metallic", 0.9)
set_property(crate, "roughness", 0.2)
set_property(crate, "base_colour", "0.8, 0.2, 0.2")
```

Basic equivalents: `CREATE LIGHT "Lamp", POINT, 2.0`,
`SET LIGHT "Lamp", "range", 10`, `SET LIGHT "Lamp", "colour", 1.0,
0.9, 0.7`, `SET LIGHT "Lamp", "shadows", TRUE`,
`SET MATERIAL "Crate", "metallic", 0.9`.

### `set_quality(mode)` -> boolean; `get_quality()` -> string

Lighting quality — the editor's quality dropdown as a function.
`set_quality` accepts (case-insensitive, `_` and spaces ignored):
`"auto"`, `"raster"`, `"raytraced"`, `"pathtracing"` (alias
`"fullpathtracing"`). Returns `true`, or `false` (plus a log line)
for an unknown mode, leaving the current mode unchanged.
`get_quality` returns the stored mode name: `"auto"`, `"raster"`,
`"ray_traced"` or `"full_path_tracing"` (note the underscores —
these are the stored names, not the `set_quality` spellings).

```lua-frag
set_quality("raytraced")
print(get_quality())   -- "ray_traced"
set_quality("ultra")   -- false; mode stays "ray_traced"
```

Modes: `auto` (default — the engine picks the highest tier the
hardware supports), `raster`, `raytraced`, `pathtracing` (full path
tracing). Forcing a tier never requires rework — the engine falls
back gracefully when the hardware cannot do it. Basic equivalent:
`SET QUALITY RAYTRACED` (an unknown mode is a transpiler error in
Basic, a `false` return in Lua).

## 6. Input — controls

Exactly eight bindable actions (no others): `move_up`, `move_down`,
`move_left`, `move_right`, `jump`, `interact`, `attack`, `pause`.
Action names are lowercased before lookup, so `"Jump"` works the
same as `"jump"`. An unknown action is rejected: the bind call
returns `false` and logs `unknown action …`.

```lua-frag
bind_control("jump", "Space")       -- remap: REPLACES all jump bindings
bind_control_add("jump", "Pad A")   -- add one more, keep the rest
unbind_control("pause")             -- remove all pause bindings
reset_controls()                    -- restore the defaults
list_controls()                     -- logs one line per bound action
local keys = get_bindings("jump")   -- { "Space", "Pad A", ... } or nil
```

### `bind_control(action, input)` -> boolean

Remaps an action: replaces **all** its bindings with the one input.
### `bind_control_add(action, input)` -> boolean

Adds one more binding, keeping the existing ones.
### `unbind_control(action)` -> boolean

Removes **all** bindings for the action.
### `reset_controls()` -> boolean

Restores the default bindings (always `true`).
### `list_controls()` -> number

Logs one line per action that still has bindings
(`jump: Space, Pad A, Touch VirtualJump`) and returns how many
actions were listed. An action with no bindings is not listed and
not counted.
### `get_bindings(action)` -> table | nil

Returns an array table of input labels for the action, or `nil` for
an unknown action. (An unbound known action returns an empty table.)

Default bindings:

- `move_up`: `W`, `ArrowUp`, `Pad LeftStickY -`
- `move_down`: `S`, `ArrowDown`, `Pad LeftStickY +`
- `move_left`: `A`, `ArrowLeft`, `Pad LeftStickX -`
- `move_right`: `D`, `ArrowRight`, `Pad LeftStickX +`
- `jump`: `Space`, `Pad A`, `Touch VirtualJump`
- `interact`: `E`, `Pad X`, `Touch VirtualInteract`
- `attack`: `Mouse Left`, `Pad B`
- `pause`: `Escape`, `P`, `Pad Start`

Input names: keyboard keys by name (`"Space"`, `"W"`, `"ArrowUp"`,
`"Escape"`), gamepad buttons (`"Pad A"`, `"Pad B"`, `"Pad X"`,
`"Pad Y"`, `"Pad Start"`), gamepad axes (`"Pad LeftStickX +"`,
`"Pad LeftStickY -"`), mouse buttons (`"Mouse Left"`,
`"Mouse Right"`, `"Mouse Middle"`), touch gestures
(`"Touch VirtualJump"`, `"Touch VirtualInteract"`).

Basic equivalents: `BIND "jump", "J"`, `BIND ADD "jump", "Pad A"`,
`UNBIND "jump"`, `RESET CONTROLS`, `LIST CONTROLS`. The MCP tools
are `list_controls`, `bind_action` (= `bind_control`), and
`get_bindings` (§10).

## 7. Events — linear When / If / Do rows (no node graph)

Visual scripting is dropdowns + checkboxes only: linear event rows,
never a node graph. In Lua you register rows directly with
`add_event_row`. The same rows are what the editor's event-row UI
and Basic `ON … ENDON` blocks produce.

### `add_event_row(when, condition, action, when_arg, condition_arg, target, arg)` -> boolean

Registers one event row; always returns `true`. The last four
arguments are optional — pass `nil` for the ones a row does not use.

```lua-frag
-- When Player collides with Coin1, if Coin1 is visible: add 10 score
add_event_row("on_collision", "is_visible", "add_score",
  "Player,Coin1", "Coin1", nil, "10")
-- ...and destroy the coin
add_event_row("on_collision", "is_visible", "destroy_object",
  "Player,Coin1", "Coin1", "Coin1", nil)
-- When the game starts: always move the player home
add_event_row("on_start", "always", "move_to", nil, nil, "Player", "0, 0, 0")
-- Optional native-audio route: request a built-in startup preset
add_event_row("on_start", "always", "play_sound", nil, nil, nil, "coin")
```

Vocabulary — these are the values the runtime and the editor
understand. `add_event_row` stores any strings you pass, but values
outside this vocabulary have no runtime meaning in v0.1:

- `when`: `"on_start"`, `"on_collision"`, `"on_key_press"`,
  `"on_click"`, `"every_frame"`.
- `when_arg`: for `on_collision` the pair as `"Player,Coin1"` (one
  comma-joined string); for `on_key_press` the key (`"Space"`); for
  `on_click` the object name; `nil` for `on_start` / `every_frame`.
- `condition`: `"always"`, `"is_visible"`, `"score_greater_than"`.
- `condition_arg`: the object name for `is_visible`, the number
  (as a string, e.g. `"10"`) for `score_greater_than`, `nil` for
  `always`.
- `action`: `"add_score"`, `"play_sound"`, `"move_to"`,
  `"destroy_object"`, `"set_property"`.
- `target`: the object the action acts on (`nil` for `add_score` /
  `play_sound`).
- `arg`: the action's argument — the score (`"10"`) for `add_score`,
  the preset name (`"jump"`, `"coin"`, `"explosion"`, or `"hit"`) for
  the opt-in native startup-sound route (other values, including file
  paths, are stored but not played by that route), the
  destination (`"0, 0, 0"`) for `move_to`, the property as
  `"key=value"` (e.g. `"visible=false"`) for `set_property`.

### `event_count()` -> number

Returns the number of registered event rows.

Basic equivalent — the same two rows as an `ON` block:

```basic
ON COLLISION "Player", "Coin1"
  IF VISIBLE "Coin1" THEN
    ADD SCORE 10
    DESTROY "Coin1"
  ENDIF
ENDON
```

Rules (same in both languages): one condition per block, no `ELSE`,
no nesting; without an `IF` the condition is `ALWAYS`. `PLAY SOUND`
registers a sound event — a top-level `PLAY SOUND` outside an event
block is an error in Basic, and Lua has no direct play-sound global.
The optional native `native-audio` PlaySession route handles only
enabled `on_start` / `always` / `play_sound` rows with one of the four
built-in preset names above. It does not decode file paths or dispatch
other triggers; default `PlaySession::new` remains headless. Basic and
Lua reach this same route through their shared event-row API.

## Draw output — bounded screen-space overlays

Scripts can emit temporary screen-space drawing commands into a
renderer-independent buffer. The script API validates each command and
caps the buffer at 128 commands; coordinates are limited to ±65,536
pixels, circle radius to `(0, 65,536]` with its full bounds inside the
coordinate limit, line widths to 0.1–4,096 pixels, and linear RGBA
components to `[0, 1]`. Commands are not scene objects and do not persist
in a project.

### `draw_rect(x, y, width, height, r, g, b, a)` -> boolean

Adds one filled rectangle. Width and height must be positive, and its
right/bottom edges must remain within the coordinate bound.

### `draw_circle(x, y, radius, r, g, b, a)` -> boolean

Adds one filled circle centered at `(x, y)`. The radius must be positive,
and the circle's full bounds must remain within ±65,536 pixels.

### `draw_line(x1, y1, x2, y2, width, r, g, b, a)` -> boolean

Adds one straight line of the requested width. Endpoints must differ.
The Android frame host tessellates it through the renderer's Lyon-backed
vector overlay path.

### `draw_cubic_bezier(x0, y0, c1x, c1y, c2x, c2y, x3, y3, width, r, g, b, a)` -> boolean

Adds one stroked cubic Bézier curve from `(x0, y0)` to `(x3, y3)` using
control points `(c1x, c1y)` and `(c2x, c2y)`. Every coordinate must be
finite and within ±65,536 pixels; width must be in `[0.1, 4,096]`.
The command shares the 128-command buffer and RGBA validation with the
rectangle, circle, and line commands.

```lua-frag
draw_rect(12, 18, 80, 32, 0.1, 0.3, 0.8, 1.0)
draw_circle(150, 48, 22, 0.95, 0.35, 0.2, 1.0)
draw_line(12, 60, 92, 60, 2.0, 1.0, 0.8, 0.1, 1.0)
draw_cubic_bezier(12, 80, 32, 60, 52, 100, 72, 80, 2.0, 0.9, 0.3, 0.2, 1.0)
```

Basic equivalents: `DRAW RECT 12, 18, 80, 32, 0.1, 0.3, 0.8, 1.0`,
`DRAW CIRCLE 150, 48, 22, 0.95, 0.35, 0.2, 1.0`, and
`DRAW LINE 12, 60, 92, 60, 2.0, 1.0, 0.8, 0.1, 1.0`; the curve is
`DRAW BEZIER 12, 80, 32, 60, 52, 100, 72, 80, 2.0, 0.9, 0.3, 0.2, 1.0`.
From Rust, `ScriptEngine::draw_commands()` clones the current buffer and
`take_draw_commands()` drains it. The script panel transfers successful
runs to transient `EditorState` output; the Android renderer consumes
those values in its next viewport frame, below opaque UI rectangles and
in command-emission order, including when rectangles, circles, lines, and
curves are mixed. The desktop GPUI viewport tabs also show a clipped 320×160
shapes-only preview; it is not a scene renderer. The Android renderer
approximates circles with cubic curves and the cubic stroke with a bounded
filled outline to keep mixed command order intact.
Lua's draw buffer accumulates until drained or the engine is discarded.
This is not a general in-game frame callback, automatic redraw loop, or
automatically refreshed gameplay surface.

## 8. GLB import

## 8. GLB import

### `import_glb(path, name?)` -> id | nil

Registers a GLB file as a model object (its `asset` is the path)
and returns the new object id. The name defaults to the file stem
(`"models/tree.glb"` -> `"tree"`). Returns `nil` (plus a log line)
for an empty path.

```lua-frag
local dragon = import_glb("models/dragon.glb", "Dragon Boss")
local tree = import_glb("models/tree.glb")   -- named "tree"
```

v0.1 import is **registration only**: it does NOT parse or validate
the GLB — that is the importers crate's job. The MCP tools
`import_glb` / `import_model` (§10) go further and validate the
file header/format before registering. Basic equivalent:
`IMPORT GLB "models/dragon.glb", "Dragon Boss"`. The manual
equivalent is `create_object("Dragon Boss", "model", 0, 0, 0)` plus
`set_property(id, "asset", "models/dragon.glb")` — write one or the
other, not both.

## 9. Score, state, and output

There is **no score counter global** in Lua in v0.1 — no
`get_score` / `set_score` / `add_score` function. Score exists only
inside event rows: the `add_score` action (§7) and the
`score_greater_than` condition. If a script needs the score as a
number, keep it in a Lua variable:

```lua-frag
local score = 0
score = score + 10
print("Score: " .. score)
```

Scene state is read with `list_objects()` + `get_property()` (§2);
from Rust, `ScriptEngine::scene()` returns a clone of the whole live
scene and `ScriptEngine::controls()` the active binding profile.

### `print(...)` / `log(...)` — captured output

Both are the same function: every argument is converted to text and
joined with tabs, and the line is appended to the engine log
(`ScriptEngine::logs()`), never to stdout. Tables print as
`"table"`, functions as `"function"`, `nil` as `"nil"`.

```lua-frag
print("hello", 42, true)   -- log line: hello<TAB>42<TAB>true
log("same as print")
```

## 10. MCP tools callable from Lua (mapping)

The MCP server (`crates/mcp-server/`) exposes tools that operate on
the same scene. From a Lua script you call the Lua column; from an
MCP client (the in-app chat, the 3D Modeling Tab) you call the MCP
column. Where a row has no Lua entry, that capability is MCP-only in
v0.1 — do not call it from Lua.

| MCP tool | Lua equivalent | Notes |
|---|---|---|
| `create_object` | `create_object` | Same name, same meaning. |
| `move_object` | `move_object` | Same. |
| `set_property` | `set_property` | Same. |
| `add_event_row` | `add_event_row` | Same. |
| `set_physics` | `set_property` with physics keys (§4) | No `set_physics` Lua global; MCP takes named fields (`mass_kg`, `friction`, `restitution`, `gravity_scale`, `is_static`, `enabled`, `ccd`, `shape`). |
| `import_glb` | `import_glb` | MCP validates the `.glb` extension + file header first; Lua registers without validating. |
| `import_model` | — (MCP-only) | Like `import_glb` but for `.gltf` / `.obj` too. No Lua global. |
| `run_play_test` | — (MCP-only) | Simulated in v0.1: advances a tick counter, returns positions unchanged (the physics crate has no stepping API yet). It never fakes physics. |
| `read_scene` | `list_objects` + `get_property` | No single Lua global returns the whole scene; from Rust use `ScriptEngine::scene()`. |
| `list_objects` | `list_objects` | Same. |
| `delete_object` | `destroy_object` | Different name, same effect. |
| `list_controls` | `list_controls` | Same. |
| `bind_action` | `bind_control` / `bind_control_add` | MCP `bind_action` remaps (like `bind_control`). |
| `get_bindings` | `get_bindings` | Same. |
| `get_basic_reference` | `basic_reference()` (Rust) | Returns `STANBEYOND-BASIC.md` whole. |
| `get_glb_workflow` | — (MCP-only) | Returns the 3D Modeling Tab GLB workflow text. |
| `get_errors`, `snapshot`, `list_mods`, `enable_mod`, `disable_mod`, `load_json_mod`, `install_mod_pack` | — (MCP-only) | Server / mod management, not script globals. |

The MCP server's own reference tool is `get_basic_reference` (Basic
only in v0.1). The Lua reference reaches MCP/chat consumers through
`lua_reference()` in this crate; there is no `get_lua_reference`
MCP tool yet.

## 11. Running Lua and Basic — one entry each

From Rust, the two entry points are symmetric:

```rust
use scripting::ScriptEngine;

let engine = ScriptEngine::new()?;

// Lua: run a string as-is.
engine.run_lua("local h = create_object(\"hero\", \"sprite\", 0, 0, 0)")?;
// (run_lua is the named entry for load_source — same call, same engine.)

// Basic: transpile to Lua, then run. One call, no manual transpile step.
engine.run_basic("LET hero = CREATE SPRITE \"hero\"\nMOVE hero, 10, 20")?;
```

Each execution entry point gets a fresh 5,000,000 Lua VM-instruction
budget, and the Lua state is capped at 64 MiB. The limits apply to
Lua, transpiled Basic, debugger runs, and watch expressions. The
script-visible `debug`, `package`/`require`, and `coroutine` libraries
and the `dofile`/`loadfile` globals are unavailable; `io` and `os` are
not loaded. The host debugger keeps its own private reference to the
debug library. The instruction budget is not a wall-clock deadline for
an individual built-in C call.

Files go through the loader (`src/loader.rs`, already working — not
rebuilt for this change): `scripts/` auto-detection by extension
(`.lua` runs as-is, `.sb` transpiles, `.wasm` is a sandboxed plugin),
alphabetical load order, manifests, enable/disable, and hot-reload
(`reload_changed` / `reload_script`). Re-running a script is
re-execution, not undo — write scripts idempotently. See
`crates/scripting/README.md` for the full loader contract.

Errors are readable in both languages (§12): Lua errors carry the
line number and message; Basic errors carry the Basic line number
(`BasicError { line, message }`).

## 12. Debugging in v0.1

Honest status: **v0.1 debug = readable errors + `print` tracing +
an opt-in line trace + a real step-through debugger.** Breakpoints
(per file, persisted in the project), step into / over / out,
continue, stop, watches, locals and the call stack — for Lua AND
STANBEYOND Basic (the transpiler is line-preserving, so a Basic
breakpoint stops on the right Basic line). The debugger is
`crates/scripting/src/debugger.rs` (`ScriptEngine::debug_start` /
`debug_continue` / `debug_step_into` / `debug_step_over` /
`debug_step_out` / `debug_stop` / `debug_eval_watch`), wired into
the editor script panel (GPUI desktop + Android Scripts panel).
A debug run executes on a scratch engine over a cloned scene and
commits the scene back only on a clean finish — a failed run or a
Stop discards the partial run (atomicity).

### Readable errors (always on)

A Lua syntax or runtime error aborts the chunk and returns a
`ScriptError` whose message names the line and the problem:

```lua-frag
-- line 3 of this chunk is not Lua:
local a = 1
local b = 2
this is not lua !!!
-- error: [string "..."]:3: syntax error near 'is' (or similar, with :3:)
```

`run_lua` / `run_basic` return that error to the caller; the editor
surfaces it, and `engine.logs()` still holds everything the script
printed before the failure. A Basic error names the Basic source
line instead (`Basic error on line 4: …`), because the transpiler
reports before any Lua runs. Unknown object kinds fail the same
way (`unknown object kind "widget"`); unknown object *ids* do not
error — the call returns `false` and logs a warning (§2).

### Line trace (opt-in)

`ScriptEngine::enable_trace()` installs an mlua line hook
(`HookTriggers::EVERY_LINE`): every executed line appends
`trace: line N` to the engine log. `disable_trace()` removes it.

```rust
engine.enable_trace()?;
engine.run_lua("local a = 1\nlocal b = 2\nprint(a + b)")?;
assert!(engine.logs().iter().any(|l| l == "trace: line 1"));
engine.disable_trace();
```

The trace is verbose by design — a loop body logs once per
iteration — so enable it on small scripts, not on a full game loop.
It is a trace, not a debugger: it cannot pause, step, or inspect
variables, and it logs line numbers only (no function names, no
locals). For pausing and inspection, use the step-through debugger
above (breakpoints in the script panel), not the trace.

### `print` tracing (always available)

The recommended v0.1 technique: `print` values at the point of
interest and read them back with `engine.logs()` (or the editor's
log panel). `print` is captured, never lost to stdout (§9).

## 13. 2D example — platformer: collect the coins

A complete, runnable Lua script (tested end-to-end: it runs in a
fresh engine, creates 4 objects and registers 2 event rows).

```lua
-- 2D platformer: collect the coins
local player = create_object("Player", "sprite", 0, 0, 0)
set_property(player, "asset", "sprites/player.png")
set_property(player, "mass", 1.0)
set_property(player, "friction", 0.5)

local coins = {}
for i = 1, 3 do
  local coin = create_object("Coin" .. i, "sprite", 2 * i, 1, 0)
  set_property(coin, "asset", "sprites/coin.png")
  coins[i] = coin
end

bind_control("jump", "Space")
bind_control_add("jump", "Pad A")

-- When the player touches Coin1 and it is visible: +10 score, coin gone
add_event_row("on_collision", "is_visible", "add_score",
  "Player,Coin1", "Coin1", nil, "10")
add_event_row("on_collision", "is_visible", "destroy_object",
  "Player,Coin1", "Coin1", "Coin1", nil)

print("platformer ready:", object_count(), "objects,", event_count(), "events")
```

Basic equivalent (same scene, same rows — see
`STANBEYOND-BASIC.md` §9 for the matching Basic program).

## 14. 3D example — light the oak tree

A complete, runnable Lua script (tested end-to-end: it runs in a
fresh engine, creates 4 objects, and sets ray-traced quality).

```lua
-- 3D scene: light the oak tree
local tree = import_glb("models/oak.glb", "Oak Tree")
set_property(tree, "static", true)
set_property(tree, "roughness", 0.8)

local sun = create_object("Sun", "light", 5, 10, 5)
set_property(sun, "light_type", "directional")
set_property(sun, "intensity", 1.5)
set_property(sun, "shadows", true)

local crate_obj = create_object("Crate", "box", 2, 0, -1)
set_property(crate_obj, "metallic", 0.9)
set_property(crate_obj, "roughness", 0.2)

local camera = create_object("Main Camera", "camera", 0, 3, 8)

set_quality("raytraced")

print("scene ready:", object_count(), "objects, quality", get_quality())
```

Basic equivalent (same scene — see `STANBEYOND-BASIC.md` §10).

## 15. What Lua does NOT have in v0.1

Deliberately not documented as Lua, because the engine cannot run
them — do not call these names from a script:

- `set_physics(...)`, `set_light(...)`, `set_material(...)` — use
  `set_property` with the §3 keys instead (§§4–5). (Basic has `SET
  PHYSICS` / `SET LIGHT` / `SET MATERIAL` statements; they transpile
  to `set_property` calls.)
- `import_model(...)` — MCP-only (§10). Lua has `import_glb` only.
- `run_play_test(...)`, `read_scene(...)`, `get_score(...)`,
  `set_score(...)`, `add_score(...)` — no such Lua globals. Score is
  an event-row action only (§§7, 9); play-testing is an MCP tool.
- `play_sound(...)` at the top level — there is no direct Lua global;
  use the shared event-row API. The optional native startup route and
  its limits are documented in §7.
- Breakpoints / stepping / watches — v0.1 debug is §12 only.

If a future version adds any of these as real globals, this document
grows with the engine first, and the parity test (§16) then enforces
the new list.

## 16. How this document is tested

- **Parity test** (`engine::tests::lua_api_parity_with_reference`):
  extracts the ```lua-api-list block above (24 names) and asserts
  every name is a non-nil Lua global in a live `ScriptEngine`.
  A documented-but-missing function fails the suite; so does a
  global the document forgot.
- **Doc-example tests** (`engine::tests::doc_lua_examples_run_end_to_end`):
  extracts the two ```lua examples (§§13–14), runs each in a fresh
  engine, and asserts on the resulting scene (object counts, event
  rows, light/material values, quality mode). Other fenced blocks in
  this file are ```lua-frag — fragments that assume surrounding
  context, intentionally not run.
- **Entry-point + debug tests**: `run_lua` / `run_basic` on a string
  each, readable errors carrying the failing line, and the
  `enable_trace` / `disable_trace` line hook.
