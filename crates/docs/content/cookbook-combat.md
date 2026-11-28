# Cookbook — Top-Down Combat

A complete, runnable top-down combat setup: a player, three
enemies, an attack event row, and a scripted attack that removes
an enemy. Both languages build the same scene.

Top-down means no gravity to fight: enemies and the player are
plain sprites on the same plane, and combat is collision + event
rows. The engine does not have a health/damage system in v0.1 —
"damage" here is an event row (touch an enemy → score, enemy gone)
plus a script-side hit counter in a Lua variable.

## Lua — spawn enemies, attack, count hits

```lua
local player = create_object("Player", "sprite", 0, 0, 0)
set_property(player, "asset", "sprites/player.png")
set_property(player, "mass", 1.0)

local enemies = {}
for i = 1, 3 do
  local enemy = create_object("Enemy" .. i, "sprite", 2 * i, 2, 0)
  set_property(enemy, "asset", "sprites/enemy.png")
  enemies[i] = enemy
end

local hits = 0
local function attack(target)
  if destroy_object(target) then
    hits = hits + 1
    print("hit! enemies down:", hits)
  else
    print("attack missed: no such enemy")
  end
end

-- Touching an enemy scores 25 and removes it (the event-row way).
add_event_row("on_collision", "is_visible", "add_score",
  "Player,Enemy1", "Enemy1", nil, "25")
add_event_row("on_collision", "is_visible", "destroy_object",
  "Player,Enemy1", "Enemy1", "Enemy1", nil)

-- The scripted way: attack Enemy2 directly.
attack("Enemy2")
print("enemies left:", object_count() - 1)
```

## Basic — the same combat

```basic
CREATE SPRITE "Player", "sprites/player.png", 0, 0
CREATE SPRITE "Enemy1", "sprites/enemy.png", 2, 2
CREATE SPRITE "Enemy2", "sprites/enemy.png", 4, 2
CREATE SPRITE "Enemy3", "sprites/enemy.png", 6, 2

ON COLLISION "Player", "Enemy1"
  IF VISIBLE "Enemy1" THEN
    ADD SCORE 25
    DESTROY "Enemy1"
  ENDIF
ENDON

DESTROY "Enemy2"
PRINT "Combat ready"
```

## Tuning notes

- **Enemy walks through walls?** Give the wall `static` physics
  and the enemy a `shape` — collision is automatic once physics
  is on, but only between objects that have physics enabled.
- **Attack feels unresponsive?** Bind `attack` to `Mouse Left`
  (the default) and add a second binding with
  `bind_control_add("attack", "Pad B")` — or `BIND ADD "attack",
  "Pad B"` in Basic.
- **Want enemy AI?** Patrol / chase / attack / flee are dropdown
  rows in the enemy-AI system (no behaviour trees, no node
  graph) — this cookbook covers the scripted half only.
