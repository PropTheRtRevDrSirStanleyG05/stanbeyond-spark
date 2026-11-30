# traversal — Vehicles, Mounts and Flying Traversal (Open-world item 57)

Fast travel that happens in the world — ride or fly there — not a
menu. Headless state machine + pure functions only; no UI here.

## Model (all `serde`, JSON — dropdown enums)

| Enum | Variants | Speed (m/s) | Turn (deg/s) |
|---|---|---|---|
| `MountKind` | Horse / Wolf / Stag | 9 / 11 / 8 | 120 / 150 / 110 |
| `VehicleKind` | Cart / Car / Boat | 6 / 25 / 7 | 70 / 90 / 45 |
| `FlyKind` | Griffin / Dragon / Glider | 18 / 30 / 12 | 100 / 80 / 60 |

`TraversalKind` wraps them (`Mount` / `Vehicle` / `Flying`, serde-tagged);
each kind exposes `speed_mps()`, `turn_rate_deg_s()`, and
`options()` value/label pairs for the editor dropdowns. Flying kinds
also have `climb_rate_mps()` (Griffin 5, Dragon 8, Glider 2).
On foot the player moves at 4 m/s, turning at 180 deg/s
(`ON_FOOT_SPEED_MPS` / `ON_FOOT_TURN_DEG_S`).

## Rider state machine

```
OnFoot --mount--> Mounted --take_off--> Flying
OnFoot <--dismount-- Mounted <--land-- Flying
```

- `mount(kind)` — only from `OnFoot`; mounting while mounted/flying
  is `TraversalError::AlreadyMounted`.
- `dismount()` — only from `Mounted`; on foot is `AlreadyOnFoot`,
  flying must `land` first (`CannotDismountFlying`). `NotFlying` is reserved for an invalid `land()` request.
- `take_off()` — only from `Mounted` on a flying kind; ground mounts
  and on-foot are `NotMountedFlying`.
- `land()` — only from `Flying`, back to `Mounted` on the same kind.
- `effective_speed_mps()` / `effective_turn_rate_deg_s()` — the
  mounted kind's params, or the on-foot values.

## Ride + flight (pure functions)

```rust
let (pose, state) = ride_step(&state, &pose, dt, forward, turn, climb, &flight);
```

`ride_step` advances a `Pose { x, y, z, yaw_deg }` by `dt` under the
current state: heading changes by the effective turn rate, position
by the effective speed along the heading. While flying, altitude
changes by the kind's climb rate and is clamped by
`clamp_altitude(alt, ceiling)` to `[0, ceiling]` (`FlightConfig {
ceiling_m, max_bank_deg }`, default ceiling 120 m, max bank 45°).
`bank_angle_deg(turn_rate, speed, turn_input, max_bank)` is pure:
bank = turn_rate × speed × 0.05 × input, clamped to ±max bank.

## Controllers seam (for the shell / round-3 worker)

`TraversalKind::controller_preset_name()` returns the ready-made
character-controller preset name (round 3, item 21) each kind drives:
`"horse"` / `"wolf"` / `"stag"`, `"cart"` / `"car"` / `"boat"`,
`"griffin"` / `"dragon"` / `"glider"`.

**Status at the time of writing: the `controllers` crate in this
workspace is an empty scaffold** (`crates/controllers/src/` is empty
— the round-3A worker has not landed it yet), so this crate takes no
dependency on it. The contract for the shell worker: when the
controllers crate lands, map `controller_preset_name()` to that
crate's preset of the same name and feed the traversal's
speed/turn-rate into it; until then the headless `ride_step` is the
movement authority. No controller API was available to depend on, and
none was invented here.

## Editor-UI seam (for the shell/editor worker)

| UI element | Crate API |
|---|---|
| Mount / vehicle / fly dropdowns | `MountKind::options()` / `VehicleKind::options()` / `FlyKind::options()` |
| Mount / dismount / take-off / land buttons | `RiderState::{mount, dismount, take_off, land}` — invalid actions surface the `TraversalError`, show it, do not apply |
| Speed display | `RiderState::effective_speed_mps()` |
| Flight ceiling control | `FlightConfig.ceiling_m` (number field); altitude shown from `RiderState::Flying.altitude_m` |
| Per-frame movement | `ride_step` with the frame `dt` and the bound inputs (see controllers seam) |

## What is NOT here (honest gaps)

- No input binding — movement inputs come from the `input` crate /
  controllers presets; `ride_step` takes plain -1..=1 inputs.
- No physics — mounts do not collide; the physics crate owns
  collision for the rider's body, this crate owns speed/turn/altitude.
- No stamina / fuel / mount health — not in scope; add as fields on
  `RiderState` if Stanley wants them.
- No fast-travel menu — deliberately: travel happens by riding/flying
  in the world (binding principle).

## Tests

`cargo test -p traversal` — 8 tests: mounting changes the effective
speed (horse 9, car 25, dragon 30 vs 4 on foot); dismount restores
on-foot control (speed + turn rate); the state machine rejects invalid
transitions (mount while mounted, take-off on foot / on a ground
mount, land while not flying, dismount on foot, dismount while flying
— then land + dismount works); flying altitude clamps to the
configured ceiling through `ride_step` (and to the ground, and to a
lower ceiling); `ride_step` is driven by mount params (horse 18 m in
2 s vs 8 m on foot; 120° turn in 1 s); banking is a pure function and
clamps to ±max bank; every kind names a controller preset; serde
round-trip for `RiderState` + `TraversalKind`.
