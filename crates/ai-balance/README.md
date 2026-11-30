# ai-balance — AI Difficulty Balancing (launch item 12)

The AI plays a level repeatedly (N runs, seeded) and suggests enemy
health / speed / spawn-rate tweaks with before/after values and a
rationale. Each suggestion is accepted or rejected via a checkbox
(`accepted: bool`, default `false`); nothing is applied until the user
accepts it.

## Two gates — ALL AI is optional (Stanley 2026-11-27, binding)

Items 11–12 are **doubly optional**. Both gates live in the shared
`AiAssist` config (`ai-playtest` crate):

| Gate | Flag | Default |
|------|------|---------|
| 1 — general AI master switch | `ai_enabled` | `false` |
| 2 — this feature | `balance_enabled` | `false` |

Every entry point checks **both, in that order, first**:

- `BalanceSession::run_balance` → `Err(BalanceError::Disabled)` when
  either gate is off, before a single run starts.
- `BalanceTools::call` (MCP tools `run_ai_balance` and
  `apply_balance_suggestion`) → refuses with
  `AI difficulty balancing is disabled — enable AI, then enable this
  feature (AiAssist.ai_enabled + balance_enabled must both be on)`.
- Nothing runs without an explicit user ask: there is no auto-run path.

Either gate off means: **no runs, no suggestions, no scene mutation,
no BYOK call**. (The balancer never consults a BYOK model at all in
v0.1 — suggestions are deterministic from run metrics — so the
off-state proof is zero runs + zero applier calls.)

### What the tests prove (counting run driver + counting applier)

- Gate 1 off + gate 2 on → tool refuses, **0 runs, 0 applier calls**.
- Gate 1 on + gate 2 off → tool refuses, **0 runs, 0 applier calls**.
- Both on + explicit tool call → pass runs (5 runs, distinct seeds),
  suggestions produced, still 0 applier calls (a run never applies).
- Both on but no call → nothing runs.
- Accepted suggestion → the right value changes (in-memory applier:
  all three kinds; real MCP: health via `mass_kg`).
- Rejected suggestion → `SkippedRejected`, 0 applier calls, value unchanged.
- Apply tool is gated too (gate 2 off + `accepted: true` → refused).

## Deterministic suggestions

`suggest_from_runs` is pure arithmetic over `RunMetrics`:

- **Too hard** (avg deaths/run > 2, or completion rate < 50%):
  health ×0.8, speed ×0.9, spawn ×0.8.
- **Too easy** (0 deaths, all runs completed, avg time < 20 s):
  health ×1.25, speed ×1.1, spawn ×1.2.
- Otherwise: no suggestions.

All values are clamped (health 1–10000, speed 0.1–50, spawn 0.05–10).

## What "apply" can and cannot do (honest v0.1 limits)

`engine-core` has **no health, speed, or spawn-rate fields**, so the
MCP server cannot set them directly. `McpApplier` maps:

| Stat | MCP mapping | Status |
|------|-------------|--------|
| Health | `set_physics` `mass_kg` | Applied — durability proxy, NOT true health; the suggestion says so |
| Speed | — | `NotAddressable`, nothing mutated |
| Spawn rate | — | `NotAddressable`, nothing mutated |

**Seam for the engine-core / shell worker:** add a real enemy
component to `GameObject` (or a per-object custom-properties map)
with `health` / `speed` / `spawn_rate` fields, plus `set_property`
support for those keys. Then `McpApplier` can map all three kinds
directly and the `NotAddressable` branches (and the `mass_kg` proxy)
go away. Until then, do not claim speed/spawn suggestions apply —
they are reported, not applied.

Two more seams:

- **Enemy stats source**: `EnemyStats` (current health/speed/spawn)
  comes from the `run_ai_balance` arguments (defaults to 100 / 5 / 1
  when omitted), not from the scene or inspector. The desktop chat does
  not yet source or validate those values against inspector settings.
- **Seeded variation**: `PlaytestRunDriver` runs one deterministic
  playtest session per run, so without game-side randomness the N runs
  measure the same playthrough N times. Varied play needs a game-side
  randomizer / seeded enemy behaviour; until then the driver proves
  repeated measurement, not varied play.

## Editor integration

The desktop GPUI chat panel now retains the latest `run_ai_balance`
report and shows one unchecked-by-default checkbox per suggestion. The
user checks the tweaks they want, then presses **Apply checked tweaks**.
The editor sends only those checked suggestions through the existing
`apply_balance_suggestion` dispatcher, refreshes the live scene, and
shows each outcome. Both AI gates are re-read at apply time, so turning
either gate off blocks a stale review list from changing the scene.

The chat prompt explicitly says that a balance run only proposes
suggestions: the model cannot mark them accepted, claim they were
applied, or call the apply tool. Only the user's checkbox selections
and Apply action can do that. `run_ai_balance` remains host-routed from
the editor chat, not registered in `mcp-server`'s own `tools/list`.

The interface reports health as applied through the documented
`mass_kg` durability proxy. Selected speed and spawn-rate suggestions
are not mutated and show their `not_addressable` reasons. The Android
chat layout does not yet render this review list or Apply control.

## Layout

- `src/suggest.rs` — `RunMetrics`, `EnemyStats`, `TweakKind`,
  `BalancingSuggestion`, `suggest_from_runs`, `BalanceConfig`.
- `src/session.rs` — `BalanceSession`, `BalanceReport`,
  `BalanceRunDriver`, `PlaytestRunDriver`.
- `src/applier.rs` — `SuggestionApplier`, `McpApplier`,
  `InMemoryApplier`, `ApplyOutcome`.
- `src/mcp.rs` — gated `run_ai_balance` + `apply_balance_suggestion`
  tools + dispatcher.
- `src/testing.rs` — `ScriptedRunDriver`, `CountingApplier`.

## Licence

MIT OR Apache-2.0 (workspace). Dependencies: serde, serde_json,
thiserror, engine-core, mcp-server, ai-playtest — all permissive.
No bundled model; BYOK only (and this crate makes no model calls).
