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
  is supplied by the caller (editor/project data) — the scene has no
  such fields to read. The host must pass the values it shows in the
  inspector.
- **Seeded variation**: `PlaytestRunDriver` runs one deterministic
  playtest session per run, so without game-side randomness the N runs
  measure the same playthrough N times. Varied play needs a game-side
  randomizer / seeded enemy behaviour; until then the driver proves
  repeated measurement, not varied play.

## Seam for the shell / editor worker (NOT built here)

1. **Two checkboxes**, both default OFF, persisted with the project
   (suggested home: the AI settings panel / chat panel, next to the
   playtester pair):
   - `AI enabled` → `AiAssist.ai_enabled` (shared with item 11)
   - `AI difficulty balancing` → `AiAssist.balance_enabled`
   The balancing checkbox must be visibly subordinate to (or disabled
   while) the master switch is off — gate 2 alone enables nothing.
2. **A "Balance difficulty" button / chat command** — the explicit user
   ask — calling `BalanceTools::call("run_ai_balance", args)` with the
   target enemy's id/name/current stats. Show the refusal string
   verbatim when the gates are off; never auto-enable.
3. **A suggestions list with one checkbox per suggestion**
   (`accepted`), plus an "Apply accepted" button calling
   `apply_balance_suggestion` per accepted suggestion (or
   `BalanceSession::apply_accepted` on the report). Show
   `not_addressable` outcomes honestly, with the reason.
4. **Register the MCP tools**: `run_ai_balance` is wired (2026-11-27,
   same host-routing as `run_ai_playtest`): the editor chat lists its
   definition from `balance_tool_definition()` in the system prompt
   and routes `tools/call` for it to `BalanceTools::call` — it is
   NOT in `mcp-server`'s own `tools/list`, which cannot host it
   (this crate depends on `mcp-server`, same as `ai-playtest`).
   `apply_balance_suggestion` is NOT wired yet: still needs a host
   route (editor button / chat tool) calling `BalanceTools::call`
   per accepted suggestion.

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
