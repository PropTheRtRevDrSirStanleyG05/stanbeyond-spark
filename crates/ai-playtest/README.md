# ai-playtest — AI Playtester (launch item 11)

A BYOK model plays the game through the MCP server and reports where it
gets stuck, where the game is too hard / too easy, and where the player
gets lost.

## Two gates — ALL AI is optional (Stanley 2026-11-27, binding)

Items 11–12 are **doubly optional**. Both gates live in one shared
config, `AiAssist` (`crates/ai-playtest/src/config.rs`, also used by
`ai-balance`):

| Gate | Flag | Default |
|------|------|---------|
| 1 — general AI master switch | `ai_enabled` | `false` |
| 2 — this feature | `playtest_enabled` | `false` |

Every entry point checks **both, in that order, first**:

- `PlaytestRunner::run` → `Err(PlaytestError::Disabled)` when either
  gate is off, before touching the driver or the model.
- `PlaytestTools::call` (MCP tool `run_ai_playtest`) → refuses with
  `AI playtester is disabled — enable AI, then enable this feature
  (AiAssist.ai_enabled + playtest_enabled must both be on)`.
- `interpreter_for` → `None` when either gate is off, so the shell
  never even constructs a `byok::ByokClient`.

Either gate off means: **no BYOK client constructed, no MCP play
session, no network call**. Nothing runs without an explicit user ask:
there is no auto-run path — a session starts only when the user
invokes the tool / presses the playtest button with both gates on.

### What the tests prove (mock/counter BYOK client)

- Gate 1 off + gate 2 on → tool refuses, **0 BYOK calls, 0 driver steps**.
- Gate 1 on + gate 2 off → tool refuses, **0 BYOK calls, 0 driver steps**.
- Both on + explicit tool call → session runs, model consulted exactly once.
- Both on but no call → nothing runs (0 calls, 0 steps).
- `use_model: false` → deterministic report, 0 model calls.
- Model failure → report still produced, `model_error` set.

## What the model does — and does not do

Observation and stall / difficulty / lost-player detection are
**deterministic code** (`src/observe.rs`), not the model. The BYOK
model is consulted only through the existing `byok` crate client, only
when both gates are on, and only once, after the run, to interpret the
deterministic findings into plain-language notes. If the model call
fails, the report is still produced.

The runner moves the player with a fixed deterministic policy (toward
the `Goal`/`Exit` object when one exists, else a slow +x patrol); it
never asks the model where to move.

## Driving the game

Through the existing MCP server as a library (`McpDriver`, built on
`mcp-server`'s `SharedState` / `handle_request` — that crate is not
modified). Tools used: `read_scene`, `run_play_test`, `move_object`,
`get_errors`.

## Seam for the shell / editor worker (NOT built here)

1. **Two checkboxes**, both default OFF, persisted with the project
   (suggested home: the AI settings panel / chat panel):
   - `AI enabled` → `AiAssist.ai_enabled`
   - `AI playtester` → `AiAssist.playtest_enabled`
   The playtester checkbox must be visibly subordinate to (or disabled
   while) the master switch is off — gate 2 alone enables nothing.
2. **A "Run AI playtest" button / chat command** — the explicit user
   ask. It must call `PlaytestTools::call("run_ai_playtest", args,
   interpreter)` with an interpreter built via `interpreter_for`
   (which returns `None` when the gates are off). Show the refusal
   string verbatim when the gates are off; never auto-enable.
3. **Register the MCP tool**: add `run_ai_playtest` (definition from
   `playtest_tool_definition()`) to the MCP server's `tools/list` and
   dispatch `tools/call` for it to `PlaytestTools::call`. This crate
   cannot edit `mcp-server`; the host wires it.
4. **Show `PlaytestReport.summary`** in the editor, plus stuck points
   (with positions/areas), the difficulty verdict with its evidence,
   and lost spots. Show `live_physics: false` honestly — see below.

## Honest limits (v0.1)

- The standalone MCP server's `run_play_test` is **simulated** unless
  the host app injected a real physics stepper, so `live_physics` is
  `false` in the standalone server (reported on every report).
  Positions still change, because the runner moves the player with
  `move_object`.
- Deaths / damage are the play loop's `PlayStats` counters, read
  **live** by `McpDriver` from `read_scene`. What counts as a death
  (fall below the kill plane at `y < -10`, enemy attack or collision
  damage reducing health to 0), damage (one hit's magnitude),
  kill and fall — and where the host play loop calls `record_*` —
  is specified in `src/driver.rs` (the `record_*` call-site spec).
  The underlying counters are cumulative, but each report subtracts the
  first snapshot so earlier play is not attributed to the current run.
  Counters are 0 only when the play loop recorded nothing (e.g. the
  standalone simulated play test). Difficulty verdicts from a live
  session can therefore rest on real deaths, including `TooHard`.
- Balance runs are **seeded**: each run resets the player to a
  seed-derived start (`PlayDriver::begin_run`, ±2 units on x/z) and
  jitters the movement step by ±20% (`run_for_balance_seeded`), so
  N runs actually differ. Same seed → same run. The single playtest
  session (`run`) stays unseeded legacy.
- The player is the object named `Player` (case-insensitive). With no
  such object the runner observes without moving anything and the
  report notes it.

## Layout

- `src/config.rs` — `AiAssist` (the two gates + thresholds).
- `src/observe.rs` — `TickObservation`, `StallDetector`,
  `LostDetector`, `DifficultyAssessor`, `RunSummary`.
- `src/driver.rs` — `PlayDriver` trait, `McpDriver`, `mcp_call`
  (shared with `ai-balance`).
- `src/runner.rs` — `PlaytestRunner` (gated session runner).
- `src/report.rs` — `PlaytestReport` + plain-language summary.
- `src/interpreter.rs` — `ModelInterpreter`, `ByokInterpreter`,
  gated `interpreter_for`.
- `src/mcp.rs` — gated `run_ai_playtest` tool definition + dispatcher.
- `src/testing.rs` — `MockInterpreter` (counting) + `ScriptedDriver`.

## Licence

MIT OR Apache-2.0 (workspace). Dependencies: serde, serde_json,
thiserror, tokio, engine-core, mcp-server, byok — all permissive.
No bundled model; BYOK only.
