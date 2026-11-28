# population — NPC Population (Open-world item 52)

Crowds, daily schedules, ambient AI; distant NPCs sleep or tick slower.
Model + headless runtime only — no UI here.

## Model (all `serde`, JSON-friendly, dropdown-first)

- `Npc { id, name, home_region, position, schedule, activity, location,
  ambient, ticks_run, band }` — `activity` / `location` are always the
  schedule's current row; `ticks_run` counts ticks actually run.
- `Schedule { rows: Vec<ScheduleRow> }` — `ScheduleRow {
  start_minutes (0..1440), activity, location }`. `activity_at(minutes)`
  returns the last row starting at or before that time; before the
  first row the day wraps to the last row. Rows need not be given
  sorted; empty / duplicate / out-of-range rows are clean errors.
- `Activity` — dropdown enum: Sleep / Eat / Work / Patrol / Socialize /
  Shop / Wander / Idle (`Activity::options()` gives value/label pairs).
- `AmbientBehaviour` — dropdown enum: Idle / Wander / Patrol / Chat /
  Work / Browse — the flavour of how the scheduled activity is performed.
- `Region { id, min, max }` — axis-aligned box; `contains()`,
  `area_sq_m()` (ground plane).
- `Density { per_100_sqm, max_npcs }` — `count_for(region)` =
  `floor(area / 100 * per_100_sqm)`, capped at `max_npcs`.
- `CrowdSpawner::spawn(region, seed, name_prefix)` — seeded (xorshift64,
  no `rand` dependency) uniform placement inside the region bounds at
  ground level; same seed reproduces identical placement. Spawned NPCs
  get a default day (Sleep 0–7h, Work 7–17h, Socialize 17–22h, Sleep
  22–24h); callers replace the schedule per NPC.

## Tick-rate scaling (documented distances + hysteresis)

| Band | Distance | Interval |
|---|---|---|
| Near | ≤ 25 m | every tick (1) |
| Mid | ≤ 75 m | every 4th tick (4) |
| Far | > 75 m | asleep — never ticked |

Hysteresis margin is 5 m on every edge: Near → Mid only past 30 m,
Mid → Near only below 20 m; Mid → Far only past 80 m, Far → Mid only
below 70 m. An NPC hovering at a band edge never flaps.

`Population::step(tick, player_pos, minutes)` is the only per-tick
entry point: it re-bands every NPC from its distance to the player,
then ticks only the NPCs that are due (advancing their schedule and
`Ticks_run += 1`). Far NPCs accumulate zero ticks. `Population::positions()`
returns last-known positions keyed by NPC id, for the `world-state` crate.

## API

```rust
let region = Region::new("market", Vec3::new(0.0, 0.0, 0.0), Vec3::new(20.0, 0.0, 50.0))?;
let spawner = CrowdSpawner::new(Density::new(2.0, 100)?);
let mut pop = Population::new(spawner.spawn(&region, 42, "villager"));
let ticked = pop.step(tick, &player_pos, minutes_past_midnight);
```

## Editor-UI seam (for the shell/editor worker)

| UI element | Crate API |
|---|---|
| NPC list / inspector | `Npc` fields; `schedule.rows` as When/Activity/Place rows |
| Activity dropdown | `Activity::options()` |
| Ambient behaviour dropdown | `AmbientBehaviour::options()` |
| Crowd density controls | `Density { per_100_sqm, max_npcs }` + `CrowdSpawner` |
| Region picker | `Region { id, min, max }`; NPC `home_region` is the region id |
| Tick-band display (debug) | `Npc.band` (`near` / `mid` / `far`), `Npc.ticks_run` |
| Persist NPC positions | `Population::positions()` → `world-state` deltas |

## What is NOT here (honest gaps)

- No pathfinding / movement — NPCs change activity, they do not walk
  to the location yet. Movement is the `navmesh` crate's job; the seam
  is `Npc.location` (named place) + `Npc.position` as the start point.
- No dialogue hookup — an NPC's `id` is the key the `dialogue` crate
  uses; wiring dialogue trees to NPCs is editor work.
- No rendering — NPCs are data; the renderer draws them from scene objects.
- Spawned NPCs share one default schedule; per-NPC schedule editing is
  editor work on `Schedule.rows`.

## Tests

`cargo test -p population` — 10 tests: schedule advances an NPC through
its day; schedule rejects empty/duplicate/out-of-range rows; unsorted
rows are sorted; spawner respects density + region bounds and is
seed-deterministic; spawner respects the max cap and zero density;
tick scaler gives the documented rates at the documented distances;
hysteresis prevents flapping at both edges; far NPCs accumulate zero
ticks over 100 ticks while near ticks 100 and mid ticks 25; schedule
advances only for ticked NPCs; serde round-trip for `Npc` + `Schedule`.
