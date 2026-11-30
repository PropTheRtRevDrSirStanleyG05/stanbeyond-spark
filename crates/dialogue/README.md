# dialogue — Dialogue + Quest System (Round 2, item 13)

NPC dialogue trees, quests, flags and rewards as dropdown rows.
Model + headless runtime only — no GPUI / wgpu here. The editor owns
all UI; this crate owns the data and the rules.

## Model (all `serde`, stored in the project JSON)

- `DialogueTree { id, title, start_node, nodes }` — one NPC conversation.
- `DialogueNode { id, speaker, text, text_key, choices }` — one NPC line.
  `text_key` is the localisation key (`localization` crate); empty
  means "no key, use `text`".
- `DialogueChoice { id, label, label_key, next_node, conditions, effects }`
  — one reply option. `next_node: None` ends the conversation.
- `FlagCondition { flag, value?, negated }` — "flag is set" / "flag ==
  value" / negated. Flags are plain strings so the editor can offer
  them as a dropdown of known flag names.
- `DialogueEffect` — `SetFlag` / `ClearFlag` / `GiveReward` /
  `SetVariable`, applied when a choice is picked.
- `Quest { id, title, description, objectives, rewards, status }`
- `QuestObjective` — `FlagSet` / `TalkTo { npc }` / `ReachScene {
  scene_id }` / `Collect { counter, count }`, each with a `label()` for
  the editor's objective list.
- `QuestLog` — all quests in a project.

## Runtime (headless)

```rust
let tree: DialogueTree = serde_json::from_str(&json)?;
tree.validate()?; // start exists, no duplicate ids, targets exist
let mut session = DialogueSession::new(&tree, flags)?;
let options: Vec<(String, String)> = session.choice_options(&tree); // dropdown list, conditions applied
let outcome: AdvanceOutcome = session.advance(&tree, "ask_help")?;  // applies effects, moves on
// outcome.flags_set / outcome.rewards_granted / outcome.ended
```

Quests:

```rust
let mut log: QuestLog = serde_json::from_str(&json)?;
log.start("planks")?;
let state = QuestState { flags, current_scene: Some("village".into()), talked_to, counters };
let just_completed: Vec<String> = log.check_all(&state); // marks Completed; IDs are notifications only
let rewards = log.turn_in("planks")?; // sole reward-claim path; marks TurnedIn
```

Rewards are returned only by `turn_in`, so a quest's rewards cannot be
granted once at completion and again at turn-in. A second turn-in is an
error.

## Editor-UI seam (for the shell/editor worker)

| UI element | Crate API |
|---|---|
| Dialogue-tree picker | `DialogueTree::node_options()` → `(id, "Speaker: text")` |
| Choice dropdown at a node | `DialogueSession::choice_options(tree)` — already filtered by flag conditions; hidden choices never appear |
| Flag dropdown (conditions/effects) | `FlagCondition::is_set / ::equals / ::not_set`; flags are `HashMap<String, String>` — the editor supplies the known flag names |
| Quest list | `QuestLog::quest_options()` → `(id, title, status)` |
| Objective checklist | `Quest::objective_checklist(&state)` → `(label, done?)` |
| Conversation log | `DialogueSession::history` — `(node, choice)` pairs |
| Localised text | `text_key` / `label_key` on nodes/choices; the `localization` crate resolves them (`localize_tree`) |

## What is NOT here (honest gaps)

- No UI of any kind (GPUI desktop / wgpu Android panels are the
  editor worker's job, using the seam table above).
- No persistence of its own: trees and quest logs serialise into the
  project JSON; the app saves/loads that file (see `versioning` for
  restore points, `save-system` for runtime saves).
- `QuestState` is built by the game runtime / editor from live scene
  state (flags, current scene, talked-to set, counters). This crate
  never touches the scene itself.
- No dialogue audio / portraits / typewriter effect — text model only.
- Choice effects cannot yet run scripts (Lua/Basic); that is a
  follow-up seam — the effect enum is the place to add a `RunScript`
  variant when the scripting crate exposes a callable entry point.

## Tests

`cargo test -p dialogue` — 13 tests: sample 3-node dialogue with a
flag-gated choice (hidden until `has_key=true`, picking it early is a
clean error), flag/reward effects, validation of bad trees, serde
round-trips (tree + session), quest completing when its flag is set
(+ counter), objective kinds against scene state, quest serde.
