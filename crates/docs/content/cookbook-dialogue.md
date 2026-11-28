# Cookbook — Dialogue

A complete, runnable scripted dialogue: an NPC, a list of lines,
and a function that advances one line at a time. Both languages
build the same scene.

**Honest limit — read this first:** there is no dialogue Lua
global and no dialogue Basic statement in v0.1, and
`set_property` has no key that sets a text object's string. The
full dialogue system (dialogue trees, choices, flags, rewards as
dropdown rows) lives in the dialogue crate and the editor — it is
not scriptable yet. What this page shows is the scripted half
that works today: lines in a script table, printed in order, with
an event row that hides the NPC when the player clicks it. When a
dialogue script global lands, this page will be rewritten to use
it — until then, do not expect `show_dialogue(...)` or anything
like it to run.

## Lua — lines in a table, advance on call

```lua
local elder = create_object("Elder", "sprite", 4, 0, 0)
set_property(elder, "asset", "sprites/elder.png")

local lines = {
  "Elder: The road north is closed, traveller.",
  "Elder: Take this coin. You will need it.",
  "Elder: Good luck. Do not trust the river."
}
local line_no = 0

local function say_next()
  line_no = line_no + 1
  if line_no <= #lines then
    print(lines[line_no])
  else
    print("Elder has nothing more to say.")
  end
end

say_next()
say_next()
say_next()
say_next()

-- Clicking the Elder hides them (the event-row half of dialogue).
add_event_row("on_click", "is_visible", "set_property",
  "Elder", "Elder", "Elder", "visible=false")
print("dialogue done, lines shown:", line_no)
```

## Basic — the same dialogue

```basic
CREATE SPRITE "Elder", "sprites/elder.png", 4, 0

PRINT "Elder: The road north is closed, traveller."
PRINT "Elder: Take this coin. You will need it."
PRINT "Elder: Good luck. Do not trust the river."
PRINT "Elder has nothing more to say."

ON CLICK "Elder"
  IF VISIBLE "Elder" THEN
    DESTROY "Elder"
  ENDIF
ENDON
```

## Tuning notes

- **Choices?** In v0.1 scripted dialogue, a choice is an `IF`
  branch on a variable (`IF met_elder = TRUE THEN … ENDIF` in
  Basic, `if … then … end` in Lua). Real choice nodes with flags
  and rewards belong to the dialogue system, not to scripts.
- **Showing text on screen?** Create a `text` object
  (`create_object("Caption", "text", 0, -3, 0)` / `CREATE TEXT
  "Caption", 0, -3, 0`) and keep it visible while the dialogue
  runs — but its string cannot be set from a script in v0.1, so
  the lines themselves still go through `print` / `PRINT` (the
  engine log) until the text-content key lands.
