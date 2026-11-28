# Cookbook — Save System

A complete, runnable scripted checkpoint: store the hero's
position and the score, move away, restore them. Both languages
build the same scene.

**Honest limit — read this first:** there is no save/load Lua
global and no save statement in Basic in v0.1. Real persistence
— numbered save slots, autosave, settings storage as JSON under a
`saves/` directory — lives in the save-system crate
(`SaveManager::save` / `load`, slot 0 = autosave, slots 1–9 =
player slots) and the editor's save dropdown. Scripts cannot write
save files yet. What this page shows is the scripted half that
works today: a checkpoint held in script variables (or a Lua
table) that you can restore after a death or a scene change. When
a script save global lands, this page will be rewritten to use
it.

## Lua — checkpoint in a table, restore on call

```lua
local hero = create_object("Hero", "sprite", 0, 0, 0)
set_property(hero, "asset", "sprites/hero.png")

local checkpoint = { x = 0, y = 0, score = 0 }
local score = 0

local function save_checkpoint()
  checkpoint.x = get_property("Hero", "x")
  checkpoint.y = get_property("Hero", "y")
  checkpoint.score = score
  print("checkpoint saved at:", checkpoint.x, checkpoint.y)
end

local function load_checkpoint()
  move_object("Hero", checkpoint.x, checkpoint.y, 0)
  score = checkpoint.score
  print("checkpoint loaded, score:", score)
end

-- Play a little, save, wander off, die, restore.
move_object("Hero", 4, 2, 0)
score = 30
save_checkpoint()
move_object("Hero", 99, 99, 0)
score = 0
load_checkpoint()
print("hero back at:", get_property("Hero", "x"), get_property("Hero", "y"))
```

## Basic — the same checkpoint

```basic
CREATE SPRITE "Hero", "sprites/hero.png", 0, 0

LET save_x = 0
LET save_y = 0
LET save_score = 0

MOVE "Hero", 4, 2
LET save_x = 4
LET save_y = 2
LET save_score = 30
PRINT "Checkpoint saved"

MOVE "Hero", 99, 99
MOVE "Hero", save_x, save_y
PRINT "Checkpoint loaded"
```

## Tuning notes

- **Why store the numbers yourself?** Basic has no
  `get_property` equivalent in v0.1 — a Basic script can only
  restore values it set itself. Lua can read the live position
  back with `get_property`, so prefer Lua for checkpoints that
  must follow the real game state.
- **Autosave:** the save-system crate's `AutosavePolicy` decides
  when the editor autosaves (slot 0) — time-based, only when the
  scene changed. That is an editor setting, not a script call.
- **Corrupt saves:** loading never panics — a corrupted save file
  returns a clean `SaveError` (`Corrupt(slot, reason)`), and slot
  numbers are validated so a bad slot can never escape the
  `saves/` directory.
