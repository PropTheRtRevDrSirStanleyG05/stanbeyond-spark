# enemy-ai — Enemy AI as Dropdown Rows (Round 3, item 25)

Enemy AI with no behaviour trees and no node graph: each enemy carries
a list of state rows, and the rows ARE the AI.

## Model (all dropdown-friendly)

- `EnemyState` — `Patrol | Chase | Attack | Flee | Idle` (one dropdown).
- `Condition` (serde-tagged enum, one dropdown + a parameter):
  - `PlayerInRange { range }` / `PlayerOutOfRange { range }`
  - `HealthBelow { fraction }` — health below a fraction of max.
  - `TimerElapsed { seconds }` — time spent in the current state.
  - `FlagSet { flag, value }` — a named game flag is set (to `value`,
    or to anything when `value` is `None`).
- `AiRow { state, condition, next_state }` — one row: "when in state X,
  if [condition], go to state Y".
- `Enemy` — `id`, `state`, `health` / `max_health`, `position`,
  `patrol_points` (visited in order, loops), `patrol_index`,
  `state_time`, `speed`, `attack_range`, `damage`, `rows`.
- `AiContext { player_pos, player_id, flags }` — the read-only world
  snapshot handed to each step.
- `EnemyRegistry` — bulk stepping + duplicate-id guard.

## Step function

`Enemy::step(dt, ctx) -> Vec<AiIntent>` — headless:

1. Advance `state_time` by `dt`.
2. Evaluate rows **in list order**, only rows whose `state` equals the
   current state; the **first** row whose condition holds triggers the
   transition (and resets `state_time`). Row order is priority order.
3. Act in the (possibly new) state for the rest of the step:
   - `Patrol` — walk toward the current waypoint; on arrival advance to
     the next (wrapping). No waypoints → `Wait`.
   - `Chase` — `MoveTo` the player.
   - `Attack` — `Attack { target_id, damage }` **only inside
     `attack_range`**; outside it, `MoveTo` the player instead of
     swinging at thin air.
   - `Flee` — `FleeFrom` the player.
   - `Idle` — `Wait`.

`AiIntent` is plain data (`MoveTo { x, y, speed }`, `FleeFrom`,
`Attack`, `Wait`). This crate never moves a physics body or applies
damage — the game loop applies intents via physics / combat.

## UI seam (for the editor / shell worker)

- Enemy inspector: one row per `AiRow` — three dropdowns (state,
  condition, next state) + the condition's parameter field; rows are
  reorderable (order = priority) and deletable; patrol waypoints are
  edited by clicking in the viewport (stored in `patrol_points`).
- Game loop: build one `AiContext` per frame (player position/id,
  flags from the `dialogue` / quest flag store), call
  `registry.step_all(dt, &ctx)`, apply `MoveTo`/`FleeFrom` as velocity
  targets through `physics`, and `Attack` through combat (cooldowns
  live in combat, not here).
- Persistence: `Enemy::to_json` / `from_json` — store per enemy in the
  project file; `EnemyRegistry` serialises as a plain struct.
- Scripting hook (future, not built): a Basic/Lua `SET ENEMY ROW`
  statement maps 1:1 onto pushing an `AiRow`; MCP `add_event_row`
  can already express the same rows as event rows if the shell wants.

## Tests (10, all passing)

`cargo test -p enemy-ai` — patrol→chase on player-in-range (and
patrol movement while the player is far); chase→attack in range then
back to chase when the player escapes; chase→flee on health-below
(20% flees, exactly 25% does not — strictly-below semantics);
attack emits intents only in range (fires at 1.0, moves at 5.0,
fires exactly at the 1.5 boundary); row order decides priority (same
two firing rows in opposite orders give opposite states); timer
condition fires at 2.0 s and resets `state_time`; flag condition
gates the transition until the flag is set; patrol advances through
waypoints and `Wait`s with none; idle waits and the registry steps
all enemies (duplicate id rejected); serde round-trip.

## Gaps / honest limits

- No pathfinding — `MoveTo` is a straight line. Walls / obstacles
  need a navigation layer (not built); enemies will walk into walls
  until physics slides them or a pathfinder is added.
- No attack cooldown, wind-up, or animation hooks — one `Attack`
  intent per step while in range; the combat system must throttle.
- No group coordination, hearing, or line-of-sight — `PlayerInRange`
  is pure distance, through walls included.
- No learning / difficulty hooks — difficulty tuning (item 12) talks
  to `speed` / `health` / `damage` fields, not to the rows.
