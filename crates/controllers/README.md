# controllers — ready-made character controllers (item 21)

Pick a preset from a dropdown, tune it with sliders. Pure Rust,
headless; depends on `engine-core`, `input`, `physics` (read-only)
+ serde/serde_json/thiserror (MIT/Apache only).

## Presets

| Dropdown | Behaviour |
|---|---|
| `Platformer` | Run + jump. Horizontal velocity approaches `move_x * speed` at `acceleration`; jump sets vertical velocity to `jump_force` only when grounded. Gravity is owned by physics, never here. |
| `TopDown` | 8-way movement, no gravity, no jump. Diagonal input is normalised (speed is `speed`, not `speed * √2`). No input decays to rest at `drag`. |
| `TwinStick` | Top-down movement + independent aim: heading follows the aim stick when it is held, else the movement direction. `attack` passes through as `attacking`. |
| `Car` | Accelerate / brake / steer. Forward speed grows at `acceleration`, braking is 2×, reverse caps at 40% of top speed. Steering only works while moving and scales with speed (`turn_rate_deg` at full speed). `force` = mass × acceleration along the facing direction. |

## Tuning — `ControllerParams` (all plain numbers, clamped)

| Field | Range | Default by preset |
|---|---|---|
| `speed` (m/s) | 0..=50 | Platformer 8, TopDown/TwinStick 6, Car 20 |
| `jump_force` (m/s) | 0..=30 | Platformer 12, others 0 (ignored) |
| `acceleration` (m/s²) | 0..=100 | Platformer 40, TopDown/TwinStick 30, Car 12 |
| `turn_rate_deg` (°/s) | 0..=720 | Car 120, others 0 (ignored) |
| `drag` (1/s) | 0..=10 | Platformer 8, TopDown/TwinStick 10, Car 0.5 |

`params.clamped()` clamps; `params.out_of_range()` names the fields
outside their range. `ControllerKind::default_params()` gives the
per-preset defaults.

## API

- `step(kind, params, input, state, dt) -> ControllerOutput` — pure.
  `dt` is clamped to 0..=0.1 s (one frame or less); non-positive `dt`
  returns the current velocity unchanged. Output: `velocity` (the
  velocity the body should be set to), `force` (extra force, car
  engine only), `heading_deg` (0 = +X, 90 = +Y), `grounded`,
  `attacking`, `speed`.
- `ControllerInput` — `move_x/move_y`, `jump` (edge), `jump_held`,
  `attack`, `aim_x/aim_y`, `accelerate`, `brake`.
  `from_actions(&["move_right", "jump"])` builds it from action
  names; `from_input_events(&input_map, &events)` resolves live
  `InputEvent`s against an `InputMap` using only the input crate's
  read-only `action_triggered` (bindings are never mutated here).
- `BodyState` + `body_state_from_world(&world, id, mass_kg, grounded, facing_deg)`
  — reads a body via the physics crate's public getters
  (`position_of` / `velocity_of`), with mass and grounded supplied
  by the caller when it already knows them. `body_state_from_world_auto(&world, id, facing_deg)`
  reads position, velocity, mass, and grounded from the world. Both
  readers take `facing_deg` from the controller's previous output;
  initialize it to `0.0`, then carry each `heading_deg` into the next frame.
- `PhysicsSink` trait + `apply_output(&mut sink, id, output)` — sets
  the velocity, applies the force when non-zero. `InMemorySink`
  records both per id (tests / headless preview). `PhysicsWorldSink`
  is the live implementation: it drives a real `PhysicsWorld`
  through `set_linear_velocity` / `apply_force` (`reset_forces`
  first, so a per-frame controller force is set, not accumulated).
  The trait seam stays mockable — controller math is tested against
  `InMemorySink`, live driving against the real world.

## Physics seam — wired (was a blocker, now closed)

`step` is pure: it RETURNS the velocity/force, it does not write
them into the simulation. The write goes through `PhysicsSink` /
`apply_output`, and `PhysicsWorldSink` implements that trait for a
real `PhysicsWorld` using the physics crate's public setters
(`set_linear_velocity` / `apply_force` / `reset_forces`). Tests
prove it live: a top-down controller drives a Rapier body through
the sink (moves right, reaches 6 m/s), and a platformer jump is
gated on the world's own `is_grounded` query and lifts the body.
Per-frame loop for the runtime: initialize `facing_deg = 0.0`; call
`body_state_from_world_auto(&world, id, facing_deg)` → `step`; assign
`facing_deg = output.heading_deg`; then call `apply_output` to a
`PhysicsWorldSink` → `PhysicsWorld::step`. Feeding the previous heading
back is required for stateful steering such as the car controller.

## Editor / runtime seam (for the shell/editor worker)

- Character panel: preset dropdown → `ControllerKind::all()`; sliders
  → `ControllerParams` fields (clamp on input); store
  `(kind, params)` on the `GameObject` (new scene fields — the
  coordinator/app worker owns the `GameObject` shape, this crate only
  consumes it).
- Per frame: `body_state_from_world_auto(&world, id, facing_deg)` → `step`
  → set `facing_deg = output.heading_deg` → `apply_output`
  to a `PhysicsWorldSink` (borrow the world, apply, drop, then
  `PhysicsWorld::step`) → `PhysicsWorld::step`.
- HUD/animation can read `ControllerOutput.speed` / `heading_deg`.

## Tests — 22, all passing (`cargo test` in this crate)

- Platformer jump gives +12 m/s when grounded, leaves the ground;
  no jump while airborne (vertical velocity untouched).
- Platformer reaches 8 m/s holding right for 1 s, stops within 2 s
  of release, faces right.
- Top-down moves diagonally at exactly 6 m/s (normalised) at 45°,
  decays to rest with no input.
- Twin-stick moves right while aiming up (heading 90°), `attacking` set.
- Car: no steering while parked; accelerates past 10 m/s; steers
  ~120°/s at full speed; engine force is mass × acceleration.
- Car heading accumulates across live frames when the prior output is
  fed back through `body_state_from_world_auto`.
- Car: braking slows it; 5 s of brake reverses it, capped at 8 m/s.
- Preset + params serde round-trip (`"car"`); params clamp to ranges
  and `out_of_range` names all five wild fields.
- `from_actions` and `from_input_events` (Space/D via the default
  `InputMap`) agree; an unbound key triggers nothing.
- `body_state_from_world` reads position/velocity from a real
  `PhysicsWorld` built from a scene; unknown id returns `None`.
  `body_state_from_world_auto` reads mass (≈2.0 kg) and grounded
  (false mid-air, true at rest) from the world itself.
- `apply_output` writes velocity + force (mass × accel = 24 N for a
  2 kg car) to `InMemorySink`; platformer output writes no force.
- Live driving through `PhysicsWorldSink`: a top-down controller
  moves a real Rapier body right and reaches 6 m/s in 1 s; a
  platformer jump gated on the world's `is_grounded` lifts the body
  off the ground; two sink `apply_force` calls in a row equal one
  frame of force (per-frame set, no accumulation).
