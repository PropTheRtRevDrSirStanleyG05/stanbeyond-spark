# Cookbook — Platformer Movement

A complete, runnable platformer movement setup: a hero with
physics, a ground to stand on, and scripted movement. Both
languages build the same scene.

Physics is automatic — the engine owns stepping, gravity, and
collision. Scripts set the values (mass, friction, bounce, CCD)
and move the hero; they never step the physics themselves.

## Lua — move helper + jump

There is no built-in "move by" global: read the position, add the
step, write it back. A jump is the same idea on the y axis — in a
real game the jump would be an event row on the `jump` action; here
the function shows the shape and the test run proves it moves the
hero.

```lua
local hero = create_object("Hero", "sprite", 0, 0, 0)
set_property(hero, "asset", "sprites/hero.png")
set_property(hero, "mass", 1.5)
set_property(hero, "friction", 0.5)
set_property(hero, "bounce", 0.1)
set_property(hero, "ccd", true)

local ground = create_object("Ground", "sprite", 0, -2.5, 0)
set_property(ground, "static", true)
set_property(ground, "scale_x", 20)

local function move_by(id, dx, dy)
  local x = get_property(id, "x")
  local y = get_property(id, "y")
  move_object(id, x + dx, y + dy, 0)
end

local function jump(id, height)
  move_by(id, 0, height)
end

-- Walk right three steps, then jump.
for step = 1, 3 do
  move_by("Hero", 1, 0)
end
jump("Hero", 2)
bind_control("jump", "Space")
print("hero at:", get_property("Hero", "x"), get_property("Hero", "y"))
```

## Basic — the same movement

```basic
CREATE SPRITE "Hero", "sprites/hero.png", 0, 0
SET PHYSICS "Hero", "mass", 1.5
SET PHYSICS "Hero", "friction", 0.5
SET PHYSICS "Hero", "bounce", 0.1
SET PHYSICS "Hero", "ccd", TRUE

CREATE SPRITE "Ground", "sprites/ground.png", 0, -2.5
SET PHYSICS "Ground", "static", TRUE

MOVE "Hero", 1, 0
MOVE "Hero", 2, 0
MOVE "Hero", 3, 2
BIND "jump", "Space"
PRINT "Hero moved right and jumped"
```

## Tuning notes

- **Hero falls through the ground?** Check the ground is
  `static` and the hero has `ccd` on — fast falls tunnel through
  thin ground without continuous collision detection.
- **Hero slides forever?** Raise `friction` on the hero and on
  the ground.
- **Hero feels floaty?** Raise `gravity` above 1.0, or raise
  `mass` — both are per-object values, set them in the script or
  in the inspector.
- **Auto-collider:** when you place an object in the viewport the
  engine auto-detects the best collider (boxy → Box, round →
  Sphere, character-like → Capsule) and adds it. The inspector
  shows the pick as an overridable dropdown with an "Auto
  Collider" checkbox; auto is the default, manual the exception.
