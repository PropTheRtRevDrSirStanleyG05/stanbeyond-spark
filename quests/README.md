# Guided First-Game Quest

The editor's interactive tutorial: it builds a real game step by step
(a 2D platformer, "Coin Rush") while the AI chat guides the user.
Content lives in `first-game.json`; the runner lives in the
`quest-runner` crate. Nothing in `editor/src/chat.rs` was modified
for this — the wiring below is the shell worker's job.

## Quest file: `first-game.json`

5 steps, each with:

- `id`, `goal` — what the step builds, shown to the user.
- `chat_prompt` — what the AI says while guiding the step. The chat
  feeds this to the BYOK LLM as the assistant message for the step;
  the LLM may rephrase it, but the actions and the check are fixed.
- `actions` — MCP tool calls, executed in order:
  `create_object`, `set_property`, `set_physics`, `add_event_row`,
  `run_play_test` (all real tools from `tool_definitions()`).
- `check` — the condition that must hold before the quest advances.
  Kinds: `object_exists {name}`, `object_count {min}`,
  `event_exists {when, action?}`,
  `property_equals {name, property, value}` (dotted path, e.g.
  `physics.enabled`), `play_test_ran {min_tick}`. Every check is
  evaluated from `read_scene` / `run_play_test` results alone.
- `hint` — shown when a step fails, so the user (or the AI) knows
  what to fix instead of guessing.

The quest builds the same game as `samples/coin-rush/` (ground,
hero, coin, score event, play test) — finishing the quest leaves the
user with a real project they can save and remix.

## Runner: `crates/quest-runner`

```rust
use quest_runner::{Quest, QuestRunner};

let quest = Quest::first_game()?;          // embedded first-game.json
assert!(quest.validate().is_empty());      // every check evaluable, every tool real

let mut runner = QuestRunner::new(state);  // state: mcp_server::SharedState
let report = runner.run(&quest);
// report.completed, report.steps[i].check_ok / .check_detail,
// report.any_live_physics (true only when a real physics stepper
// was attached to the state; simulated play tests still advance
// the tick and are reported honestly as simulated).
```

`Quest::load(path)` loads any quest JSON from disk;
`Quest::first_game()` uses the embedded copy so the editor never
needs the file on disk at runtime.

## Seam: how the chat UI hooks in (shell worker — DO NOT edit chat.rs here)

`ChatSession` (in `crates/editor/src/chat.rs`) holds its in-process
MCP state in a **private** field `mcp: SharedState`, and there is
currently no accessor for it. The shell worker should add exactly
one method to `ChatSession`:

```rust
/// Clone of the in-process MCP state, for the quest runner.
/// (Add to `impl ChatSession` in crates/editor/src/chat.rs.)
pub fn quest_state(&self) -> mcp_server::SharedState {
    self.mcp.clone()
}
```

Then the chat panel (or the shell) runs the quest like this:

```rust
use quest_runner::{Quest, QuestRunner};

// On "Start first-game quest" (dropdown/button in the chat panel):
let quest = Quest::first_game()?;
let mut runner = QuestRunner::new(chat.quest_state());
// Before each step, send the step's chat_prompt through the normal
// chat flow so the BYOK LLM guides the user in its own words:
for step in &quest.steps {
    chat.send(editor, &format!("Quest step: {}", step.chat_prompt))?;
    // ... then runner advances that step, or run the whole quest:
}
let report = runner.run(&quest);
// Show report.steps[i].check_detail per step; on failure show the
// step's `hint` and offer "Retry step".
```

Notes for the shell worker:

- The quest mutates the editor scene through the MCP state. After
  the run, sync the scene back into the `EditorState` the same way
  `ChatSession::call_mcp_tool` already does (copy `state.scene`
  into `editor.scene` under the lock). The quest runner itself only
  touches the MCP state, never the editor.
- The play-test step is **live** only when the shell has attached a
  real physics stepper (`ChatSession::attach_physics_stepper`,
  already exists). Without one it is simulated and the report says
  so (`live_physics: Some(false)`); the quest still completes,
  because the tick advances. Do not present a simulated play test
  as live physics.
- `QuestRunner::run` stops at the first failing step and reports
  `failed_step`; the chat should surface that step's `hint`.
- No chat.rs changes are needed for the headless proof: the
  quest-runner tests run the whole quest against a fresh
  `EngineState::new_shared()` (simulated) and again with a real
  physics stepper attached (live, hero actually falls).
