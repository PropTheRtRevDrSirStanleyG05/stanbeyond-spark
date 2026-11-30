# STANBEYOND Basic Guide — Scripting in Basic

STANBEYOND Basic is a BlitzBasic (Blitz3D-style) inspired dialect
that transpiles to Lua and runs on the same engine as Lua. Basic and
Lua are both first-class: code directly in either language, and the
connected AI writes both. One statement per line, keywords are
case-insensitive, comments are `REM …` or `; …`, strings use double
quotes, booleans are `TRUE` and `FALSE`.

**Single source of truth:** the full language reference is
`crates/scripting/STANBEYOND-BASIC.md`, exposed as
`scripting::basic_reference()`. This docs crate re-exports it
(`docs::basic_reference()`) and never keeps a second copy. This page
is the short guided tour; the reference is the complete list. If
this page and the reference ever disagree, the reference wins and
this page is wrong — report it as a docs bug.

## Basics — variables, control flow, functions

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
`>=`, `AND`, `OR`, `NOT`. `FOR` takes an optional `STEP`
(`FOR i = 10 TO 1 STEP -1`). User functions:

```basic
FUNCTION add(a, b)
  RETURN a + b
ENDFUNCTION

PRINT add(2, 3)
```

## Objects — CREATE, MOVE, SET, DESTROY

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
intensity. `MOVE` takes `x, y` and an optional `z`. Objects are
referenced by name (a string) or by an id variable:
`LET hero = CREATE SPRITE "hero"` then `MOVE hero, 10, 20`.
`DESTROY` removes the object; unknown names are ignored, not an
error.

## SET PHYSICS — physics is automatic

The engine owns stepping (fixed timestep, substeps, CCD). Scripts
only set the per-object values.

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

## SET LIGHT and SET MATERIAL — lighting is automatic

The engine owns shadows, falloff, and the PBR response. Pick the
light type and intensity; pick the material values.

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

Lighting quality — one statement:

```basic
SET QUALITY RASTER
```

Modes: `AUTO` (default — the engine picks the highest tier the
hardware supports), `RASTER`, `RAYTRACED`, `PATHTRACING` (full path
tracing). An unknown mode is a transpiler error.

## Event rows — ON … ENDON

An editor event row `When on_collision / If is_visible / Do
add_score` is exactly:

```basic
ON COLLISION "Player", "Coin"
  IF VISIBLE "Coin" THEN
    ADD SCORE 10
    DESTROY "Coin"
  ENDIF
ENDON
```

Event triggers: `ON START`, `ON COLLISION "a", "b"`,
`ON KEY "Space"`, `ON CLICK "obj"`, `EVERY FRAME`. Conditions:
`VISIBLE "obj"`, `SCORE > n`, `ALWAYS`. Actions: `ADD SCORE n`,
`PLAY SOUND "file"`, `MOVE "obj", x, y`, `DESTROY "obj"`,
`SET "obj", "key", value`.

Rules: one `IF` condition per block (no `ELSE`, no nested `IF`);
without an `IF` the condition is `ALWAYS`. Only the five actions
above may appear inside a block. `PLAY SOUND` registers the sound
as an event action — there is no audio system in v0.1, so a
top-level `PLAY SOUND` outside an event block is an error.
`STOP` halts the script; `END` does the same.

## Screen-space drawing — DRAW RECT / DRAW CIRCLE / DRAW LINE / DRAW BEZIER

Successful script runs can return bounded, temporary 2D drawing
commands. Coordinates are screen pixels from the top-left; the Android
viewport renderer displays them below opaque UI chrome and preserves
the order of mixed rectangles, circles, lines, and curves. The desktop
GPUI 2D/3D tabs also show a clipped 320×160 shapes-only preview, not a
scene render.
This is not an in-game frame callback.

```basic
DRAW RECT 12, 18, 80, 32, 0.1, 0.3, 0.8, 1.0
DRAW CIRCLE 150, 48, 22, 0.95, 0.35, 0.2, 1.0
DRAW LINE 12, 60, 92, 60, 2.0, 1.0, 0.8, 0.1, 1.0
DRAW BEZIER 12, 80, 32, 60, 52, 100, 72, 80, 2.0, 0.9, 0.3, 0.2, 1.0
```

`DRAW BEZIER` takes start point, two control points, end point, stroke
width, then linear RGBA. These statements produce the same command
values as `draw_rect`, `draw_circle`, `draw_line`, and
`draw_cubic_bezier` in Lua. See the full `STANBEYOND-BASIC.md` reference
for argument bounds and host behavior.

## Controls — BIND, UNBIND, RESET CONTROLS

```basic
REM Rebind jump to J, keep a gamepad button as well
BIND "jump", "J"
BIND ADD "jump", "Pad A"
LIST CONTROLS
```

`BIND` replaces ALL bindings for the action; `BIND ADD` keeps the
existing bindings and adds one more; `UNBIND` removes them all;
`RESET CONTROLS` restores the defaults; `LIST CONTROLS` prints the
current bindings. Default actions (exactly these eight names — no
others): `move_up`, `move_down`, `move_left`, `move_right`,
`jump`, `interact`, `attack`, `pause`. Input names: keyboard keys
by name (`"Space"`, `"W"`, `"ArrowUp"`, `"Escape"`), gamepad
buttons (`"Pad A"`, `"Pad B"`, `"Pad X"`, `"Pad Y"`,
`"Pad Start"`), gamepad axes (`"Pad LeftStickX +"`,
`"Pad LeftStickY -"`), mouse buttons (`"Mouse Left"`,
`"Mouse Right"`, `"Mouse Middle"`), touch gestures
(`"Touch VirtualJump"`, `"Touch VirtualInteract"`). An unknown
action is rejected (the bind call returns false and logs it).

## IMPORT GLB

```basic
IMPORT GLB "models/dragon.glb", "Dragon Boss"
```

`IMPORT GLB` already places the model in the scene (named after
the file unless a name is given). It does not parse or validate the
GLB itself — that is the importers crate's job. The manual
equivalent is `CREATE MODEL` plus an asset path — in a real script
write one or the other, not both.

## Basic vs Lua — which to write?

Same engine, same scene, same result. Basic is the shorter read
for event rows and object setup (`ON COLLISION … ADD SCORE` reads
like the editor's dropdown rows); Lua is the better fit for
tables, helper functions with multiple return values, and anything
that needs a real loop over game data. The AI in the in-app chat
writes both — the chat context is flooded with this reference AND
the Lua reference, so it picks the language you ask for.
