# anim-state — Animation State Machine as Dropdown Rows

Round 5, item 37. No node graph: a state machine is a list of states
(dropdown enums) plus a list of transition rows. Each row is four
cells: **from-state** (dropdown), **condition** (dropdown + number/flag
parameter), **to-state** (dropdown), **blend time** (seconds).

## API

- `AnimState` — `Idle | Run | Jump | Fall | Attack | Crouch`
  (`from_name` / `name`; unknown names are a clean
  `AnimError::UnknownState`, never a panic or silent fallback).
- `Condition` — `SpeedAbove { threshold }`, `SpeedBelow { threshold }`,
  `JumpPressed`, `Grounded { grounded }`, `TimerElapsed { seconds }`,
  `FlagSet { flag, value }`, `Always`. `Condition::parse(name, param)`
  builds one from a dropdown name; unknown names return
  `AnimError::UnknownCondition` listing the known names.
- `TransitionRow { from, condition, to, blend_seconds }`.
- `StateMachine { name, states, initial, rows }` — `validate()` rejects
  rows using states outside the list, negative blend times, and
  self-transitions. `StateMachine::locomotion()` is the classic
  idle → run → jump → fall → idle machine.
- `AnimController` — headless runtime. `step(&AnimContext, dt)` returns
  `StepOutcome { state, blend_from, blend_progress, transitioned }`.
  Rows matching the current state are checked **in list order; the
  first whose condition holds wins** — row order is priority order.
- `AnimContext { speed, jump_pressed, grounded, flags }` — fed by the
  game loop once per frame.
- Everything is serde: `StateMachine::to_json / from_json`.

## UI seam (editor worker)

- Animation panel: a dropdown for the machine's state list, a rows
  table (from / condition / to / blend), and a "current state + blend
  progress" readout fed by `StepOutcome`. Blend time is a number field,
  0.0 = instant cut.
- The editor stores the `StateMachine` JSON in the project file; the
  game loop owns one `AnimController` per animated object, calls
  `step` once per frame with the object's speed / jump / grounded /
  flags, and drives the animation player from `StepOutcome.state` and
  `blend_progress` (the player itself — sprite frames / skeletal pose
  blending — is the animation editor's job, item 5; this crate only
  decides *which* state plays and *how far* the blend has got).
- MCP seam (later): `set_anim_state_machine` / `add_anim_row` would
  take the same JSON; no MCP tool exists yet in this crate.

## Tests (10)

`cargo test -p anim-state` — idle→run on speed, run→jump on jump
input, jump→fall when airborne then idle on landing, row order
decides priority (same inputs, reordered rows flip the winner),
unknown condition returns a clean error (both `parse` and serde),
unknown state error, blend progress advances and finishes, timer +
flag conditions, `validate` rejects bad machines, serde round-trip.
