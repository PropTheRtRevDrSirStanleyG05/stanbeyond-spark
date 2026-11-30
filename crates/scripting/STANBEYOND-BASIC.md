# STANBEYOND Basic — Language Reference (v0.1)

**Status:** v0.1 — complete. The scripting crate owns this document.
The reference matches EXACTLY what the transpiler in
`crates/scripting/` supports. Do not document a statement the
transpiler cannot run; if the reference needs a statement, implement
it in the transpiler first, then document it. Every ```basic
example in this file is tested: it transpiles AND runs through the
mlua engine.

**Lua companion:** `LUA-API.md` in this crate — the full Lua engine
API reference, exposed as `scripting::lua_reference()`. Lua and
STANBEYOND Basic are both first-class scripting languages: code
directly in Lua AND in Basic; Basic transpiles to Lua and both run
on the same engine, the same globals, the same scene. Every Lua call
in `LUA-API.md` lists its Basic equivalent where one exists, and
every Basic statement here maps to the Lua global it transpiles to.

STANBEYOND Basic is a BlitzBasic (Blitz3D-style) inspired dialect that
transpiles to Lua (mlua). Easy to learn, not a clone. It is the
scripting language the connected AI writes — see "Flooding" below.

## Flooding contract (binding)

This reference is loaded, whole, into:
- the in-app chat system prompt (editor chat panel, GPUI desktop +
  wgpu Android),
- the MCP server context (`get_basic_reference` tool + server
  instructions + tool descriptions for create_object, add_event_row,
  set_property, set_physics, import_glb, run_play_test),
- the 3D Modeling Tab context (alongside the GLB workflow).

Single source of truth: `crates/scripting/src/lib.rs` exposes
`pub fn basic_reference() -> &'static str` via `include_str!` of this
file. No duplicated copies. The chat and MCP load that function (or
this file at runtime as fallback) — never a paraphrase. The Lua
companion is `lua_reference()` (`LUA-API.md`); Lua and Basic are both
first-class, and the chat/MCP load the Lua reference the same way
when the user asks for Lua.

## 1. Basics

- One statement per line. Case-insensitive keywords.
- Comments: `REM comment text` or `; comment text`.
- Variables are untyped; numbers and strings. `LET x = 5` or `x = 5`.
- Strings use double quotes: `"hello"`.
- Booleans are `TRUE` and `FALSE`.
- Objects are referenced by name (string), e.g. `"Player"`, or by an
  id variable: `LET hero = CREATE SPRITE "hero"` then
  `MOVE hero, 10, 20`. The engine tries the id first, then the name
  (first match wins — keep names unique).

## 2. Keywords (complete list — transpiler supports every one)

`PRINT`, `LET`, `IF`, `THEN`, `ELSEIF`, `ELSE`, `ENDIF`, `FOR`, `TO`,
`STEP`, `NEXT`, `WHILE`, `WEND`, `REM`, `CREATE`, `MOVE`, `DRAW`, `SET`,
`DESTROY`, `PLAY`, `STOP`, `FUNCTION`, `ENDFUNCTION`, `RETURN`, `ON`,
`ENDON`, `EVERY`, `ADD`, `IMPORT`, `BIND`, `UNBIND`, `RESET`, `LIST`,
`END`.

`SET` sub-keywords: `PHYSICS`, `LIGHT`, `MATERIAL`, `QUALITY`.

`PLAY` and `ADD` only work inside an `ON ... ENDON` event block
(see §8). `STOP` halts the script; `END` does the same.

## 3. Types

- Number (integer or float), String, Boolean (`TRUE` / `FALSE`).
- Objects are referenced by name (string), e.g. `"Player"`, or by
  an id variable (see §1).

## 4. Control flow

```basic
score = 15
lives = 3

IF score > 10 THEN
  PRINT "You win!"
ELSE
  PRINT "Keep going"
ENDIF

FOR i = 1 TO 10
  PRINT i
NEXT

WHILE lives > 0
  PRINT "Alive"
  lives = lives - 1
WEND
```

Conditions use `=` (equals), `<>` (not equals), `<`, `>`, `<=`,
`>=`, `AND`, `OR`, `NOT`. `ELSEIF` works like `IF` after the first
branch. `FOR` takes an optional `STEP` (e.g. `FOR i = 10 TO 1
STEP -1`).

User functions:

```basic
FUNCTION add(a, b)
  RETURN a + b
ENDFUNCTION

PRINT add(2, 3)
```

## 5. Objects — 2D and 3D

```basic
CREATE SPRITE "Player", "sprites/player.png", 0, 0
CREATE MODEL "Oak Tree", "models/oak.glb", -3, 0, -2
CREATE BOX "Crate", 2, 1, 0
CREATE LIGHT "Sun", DIRECTIONAL, 1.5
MOVE "Player", 10, 5
SET "Player", "visible", TRUE
DESTROY "Coin"
```

`CREATE` kinds: `SPRITE`, `MODEL`, `BOX`, `LIGHT`, `CAMERA`,
`TEXT`. Sprites and models take an optional asset path and then
`x, y, z` (z defaults to 0; a sprite's z is always 0). Boxes,
cameras and text take just `x, y, z`. Lights take an optional type
(`DIRECTIONAL`, `POINT`, `SPOT`, `AMBIENT`, `HEMISPHERE`) and an
intensity. `MOVE` takes `x, y` and an optional `z`.
`DESTROY` removes the object (unknown names are ignored, not an
error).

## 6. Physics (automatic — the engine owns stepping)

```basic
CREATE SPRITE "Player", "sprites/player.png", 0, 0
CREATE BOX "Crate", 2, 1, 0

SET PHYSICS "Player", "mass", 2.0
SET PHYSICS "Player", "friction", 0.5
SET PHYSICS "Player", "bounce", 0.2
SET PHYSICS "Player", "gravity", 1.0
SET PHYSICS "Crate", "static", TRUE
```

Physics keys: `mass` (kg), `friction`, `bounce` (restitution),
`gravity` (gravity scale, 1.0 = normal), `static` (never moves),
`enabled` (participates in physics at all), `ccd` (continuous
collision detection), `shape` (`SPHERE`, `BOX`, `CAPSULE`, `MESH`,
`PLANE`). The quoted form above and the bare form
(`SET PHYSICS hero, MASS 2.5`) both work.

## 7. Lighting (automatic — the engine owns shadows/falloff/PBR)

```basic
CREATE LIGHT "Lamp", POINT, 2.0
CREATE BOX "Crate", 2, 1, 0
SET LIGHT "Lamp", "range", 10
SET LIGHT "Lamp", "colour", 1.0, 0.9, 0.7
SET LIGHT "Lamp", "shadows", TRUE
SET MATERIAL "Crate", "metallic", 0.9
SET MATERIAL "Crate", "roughness", 0.2
```

Light keys: `light_type`, `intensity`, `range`, `angle` (spot cone,
degrees), `shadows`, `colour` (`"r, g, b"`, 0.0–1.0). Material keys:
`metallic`, `roughness`, `emissive`, `base_colour`. Setting a light
key on any object gives it a light. `colour` means the light colour
on an object that has a light, otherwise the material base colour.

Lighting quality (the editor's quality dropdown) — one statement:

```basic
SET QUALITY RAYTRACED
```

Modes: `AUTO` (default — the engine picks the highest tier the
hardware supports), `RASTER`, `RAYTRACED`, `PATHTRACING` (full path
tracing). An unknown mode is a transpiler error. `SET QUALITY`
forces a tier; the engine still falls back gracefully when the
hardware cannot do it — same scene, same project, no rework.

## Script-generated 2D overlay commands

Top-level `DRAW RECT x, y, width, height, r, g, b, a` emits a filled
screen-space rectangle; `DRAW CIRCLE x, y, radius, r, g, b, a` emits a
filled circle centered at `(x, y)`; `DRAW LINE x1, y1, x2, y2, width,
r, g, b, a` emits a straight stroke; and `DRAW BEZIER x0, y0, c1x, c1y,
c2x, c2y, x3, y3, width, r, g, b, a` emits a cubic Bézier stroke. These
map to Lua's `draw_rect`, `draw_circle`, `draw_line`, and
`draw_cubic_bezier` exactly. Coordinates are top-left-origin pixels,
bounded to ±65,536; rectangle dimensions are positive with right/bottom
edges within the bound; circle radius is positive and its full bounds stay
within ±65,536; stroke widths are 0.1–4,096 pixels; and linear RGBA
components must be finite in `[0, 1]`.
The shared buffer accepts at most 128 commands per engine.
These commands are transient output, not scene objects, and are only
accepted outside `ON ... ENDON` event blocks. Successful script-panel
runs transfer the output to the editor; the Android frame renderer
consumes it in command-emission order across rectangles, circles, lines,
and curves, below opaque UI chrome, and only in the 2D/3D viewport panels.
The desktop GPUI viewport tabs also show the same commands in a clipped
320×160 shapes-only preview, not as scene geometry. The Android renderer
approximates circles with cubic curves and cubic strokes with bounded
filled outlines to preserve mixed-command order. This is not a per-frame
gameplay callback.

## 8. Event rows — every When/If/Do row has a Basic equivalent

An editor event row `When on_collision / If is_visible / Do add_score`
is exactly:

```basic
ON COLLISION "Player", "Coin"
  IF VISIBLE "Coin" THEN
    ADD SCORE 10
    DESTROY "Coin"
  ENDIF
ENDON
```

Event triggers: `ON START`, `ON COLLISION "a", "b"`, `ON KEY "Space"`,
`ON CLICK "obj"`, `EVERY FRAME`. Conditions: `VISIBLE "obj"`,
`SCORE > n`, `ALWAYS`. Actions: `ADD SCORE n`, `PLAY SOUND "name"`,
`MOVE "obj", x, y`, `DESTROY "obj"`, `SET "obj", "key", value`.

Rules: one `IF` condition per block (no `ELSE`, no nested `IF`);
without an `IF` the condition is `ALWAYS`. Only the five actions
above may appear inside a block. `ON COLLISION` records the pair as
its trigger argument (`"Player,Coin"`). A top-level `PLAY SOUND`
outside an event block is an error. The optional native `native-audio`
PlaySession route handles only enabled `ON START` / `ALWAYS` / `PLAY
SOUND` rows whose argument is one of the built-in preset names
`"jump"`, `"coin"`, `"explosion"`, or `"hit"`:

```basic
ON START
  PLAY SOUND "coin"
ENDON
```

File paths and other triggers (including collision rows) are still
registered as event data but are not played by this limited route; the
default `PlaySession::new` remains headless. This is the same shared
event-row capability that Lua reaches with `add_event_row`.

## 9. 2D example — collect the coins

```basic
CREATE SPRITE "Player", "sprites/player.png", 0, 0
CREATE SPRITE "Coin", "sprites/coin.png", 2, 1
SET PHYSICS "Player", "mass", 1.0

ON COLLISION "Player", "Coin"
  IF VISIBLE "Coin" THEN
    ADD SCORE 10
    PLAY SOUND "sounds/coin.wav"
    DESTROY "Coin"
  ENDIF
ENDON
```

## 10. 3D example — light the oak tree

```basic
CREATE MODEL "Oak Tree", "models/oak.glb", -3, 0, -2
CREATE LIGHT "Sun", DIRECTIONAL, 1.5
SET LIGHT "Sun", "shadows", TRUE
SET PHYSICS "Oak Tree", "static", TRUE
SET MATERIAL "Oak Tree", "roughness", 0.8
```

## 11. 3D Modeling Tab — Basic + GLB workflow

In the 3D Modeling Tab the AI also knows the GLB workflow (see the
tab context in `crates/glb-tab/`): dataset 1 library search over the
3,918 GLBs in 40 domains, dataset 2 RAG code-gen (Three.js code ->
GLB export -> validate -> import), and the MCP tools `import_glb`,
`create_object`, `set_property`. A generated model enters the scene
as:

```basic
IMPORT GLB "models/dragon.glb", "Dragon Boss"
CREATE MODEL "Dragon Boss", "models/dragon.glb", 0, 0, 0
```

`IMPORT GLB` already places the model in the scene (named after the
file unless a name is given — here `"Dragon Boss"`); it does not
parse or validate the GLB itself, that is the importers crate's job.
The `CREATE MODEL` line is the manual equivalent — in a real script
write one or the other, not both.

## 12. Controls

Control statements rebind the game's actions. `BIND` replaces ALL
bindings for the action; `BIND ADD` keeps the existing bindings and
adds one more; `UNBIND` removes them all; `RESET CONTROLS` restores
the defaults; `LIST CONTROLS` prints the current bindings.

```basic
REM Rebind jump to J, keep a gamepad button as well
BIND "jump", "J"
BIND ADD "jump", "Pad A"
LIST CONTROLS
```

Default actions (exactly these eight names — no others):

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
(`"Touch VirtualJump"`, `"Touch VirtualInteract"`). An unknown
action is rejected (the bind call returns false and logs it) — use
exactly the action names above.
