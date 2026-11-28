# Getting Started — Your First Game in an Hour

Welcome to STANBEYOND Spark. This guide walks you through the same
five steps as the guided first-game quest (`quests/first-game.json`, quest id `first-game`,
title "Your First Game: Coin Rush"). The quest runs inside the
editor with the AI chat guiding you and checks each step against the
live scene through the MCP server — the quest only advances when the
game is actually built. This page is the written version of that
quest, so you can follow it with or without the chat open.

Quest steps (ids, in order): `ground`, `hero`, `coin`,
`score-event`, `play-test`.

## Step 1 — Ground (`ground`)

Every platformer needs ground. A wide, static 2D sprite at the
bottom of the level. "Static" means physics never moves it, so the
hero can stand on it.

```lua
local ground = create_object("Ground", "sprite", 0, -2.5, 0)
set_property(ground, "asset", "sprites/ground.png")
set_property(ground, "scale_x", 20)
set_property(ground, "scale_y", 1)
set_property(ground, "static", true)
set_property(ground, "friction", 0.8)
print("ground ready:", get_property("Ground", "static"))
```

```basic
CREATE SPRITE "Ground", "sprites/ground.png", 0, -2.5
SET PHYSICS "Ground", "static", TRUE
SET PHYSICS "Ground", "friction", 0.8
PRINT "Ground ready"
```

The quest checks this step with `object_exists` on the object named
`Ground`.

## Step 2 — Hero (`hero`)

The star of the show: a hero sprite above the ground, with physics
on, so gravity pulls it down onto the ground when you play-test.

```lua
local hero = create_object("Hero", "sprite", -4, 0, 0)
set_property(hero, "asset", "sprites/hero.png")
set_property(hero, "mass", 1.5)
set_property(hero, "friction", 0.5)
set_property(hero, "bounce", 0.1)
set_property(hero, "physics_enabled", true)
set_property(hero, "ccd", true)
print("hero ready, mass:", get_property("Hero", "mass"))
```

```basic
CREATE SPRITE "Hero", "sprites/hero.png", -4, 0
SET PHYSICS "Hero", "mass", 1.5
SET PHYSICS "Hero", "friction", 0.5
SET PHYSICS "Hero", "bounce", 0.1
SET PHYSICS "Hero", "ccd", TRUE
PRINT "Hero ready"
```

The quest checks this step with `property_equals`:
`Hero` / `physics.enabled` == `true`.

## Step 3 — Coin (`coin`)

A platformer needs something to collect. A light, bouncy coin in
the air above the ground.

```lua
local coin = create_object("Coin 1", "sprite", -1, 2, 0)
set_property(coin, "asset", "sprites/coin.png")
set_property(coin, "scale_x", 0.6)
set_property(coin, "scale_y", 0.6)
set_property(coin, "mass", 0.2)
set_property(coin, "bounce", 0.1)
set_property(coin, "physics_enabled", true)
print("coin ready:", object_count(), "objects")
```

```basic
CREATE SPRITE "Coin 1", "sprites/coin.png", -1, 2
SET PHYSICS "Coin 1", "mass", 0.2
SET PHYSICS "Coin 1", "bounce", 0.1
PRINT "Coin ready"
```

The quest checks this step with `object_exists` on `Coin 1`.

## Step 4 — Score event (`score-event`)

The coin is there, but nothing happens when the hero touches it —
yet. Add your first event row, the dropdown way: WHEN the hero
collides with a coin, IF the coin is visible, DO add 10 points.
No code, no node graph — just one row. In a script the same row is
one `add_event_row` call (Lua) or one `ON … ENDON` block (Basic).

```lua
add_event_row("on_collision", "is_visible", "add_score",
  "Hero,Coin 1", "Coin 1", nil, "10")
add_event_row("on_collision", "is_visible", "destroy_object",
  "Hero,Coin 1", "Coin 1", "Coin 1", nil)
print("score event ready:", event_count(), "event rows")
```

```basic
ON COLLISION "Hero", "Coin 1"
  IF VISIBLE "Coin 1" THEN
    ADD SCORE 10
    DESTROY "Coin 1"
  ENDIF
ENDON
PRINT "Score event ready"
```

The quest checks this step with `event_exists`: an `add_score`
row on `on_collision`.

## Step 5 — Play-test (`play-test`)

Your game is built — time to play it. Press Play in the editor, or
run the quest's play test, which steps the physics 60 ticks
(1 second). Watch the hero: gravity should pull it down toward the
ground.

Honest limit, stated in the quest itself: the MCP `run_play_test`
tool is simulated in v0.1 unless the host app has attached the real
physics stepper — the quest reports the test as simulated in that
case. The physics step itself is proven by the editor's Play button
and by the physics crate's own tests. The quest checks this step
with `play_test_ran` and `min_tick` 60.

## What to do next

- **Make it yours:** move the coin, add two more coins, change the
  score from 10 to 25. See the cookbook: platformer movement,
  top-down combat, dialogue, and the save system.
- **Learn the languages:** the Lua guide and the STANBEYOND Basic
  guide in this docs panel. Both languages run on the same engine
  and the same scene.
- **Remix a sample game:** the three sample games (2D platformer,
  3D adventure, top-down shooter) are complete games you can open,
  play, and change.
