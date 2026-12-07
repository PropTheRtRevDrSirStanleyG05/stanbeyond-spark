//! STANBEYOND Spark — ready-made character controllers
//! (launch-competitiveness item 21)
//!
//! Pick a preset from a dropdown ([`ControllerKind`]: Platformer /
//! TopDown / TwinStick / Car), tune it with checkboxes/sliders
//! ([`ControllerParams`], plain numbers with documented ranges), and
//! the engine moves the character. Each preset has a pure `step`
//! function: input actions (from the [`input`] crate's action model,
//! read-only — this crate never mutates bindings) + physics state
//! (read from [`physics::PhysicsWorld`] via its public read-only
//! getters) -> [`ControllerOutput`] (desired velocity + force +
//! heading).
//!
//! ## Physics seam
//!
//! `step` is pure: it RETURNS the velocity/force the body should
//! have. The write into the simulation goes through the
//! [`PhysicsSink`] trait ([`apply_output`]); [`PhysicsWorldSink`]
//! implements that trait for a real [`physics::PhysicsWorld`] using
//! the physics crate's public setters
//! (`set_linear_velocity` / `apply_force` / `reset_forces`), and
//! [`body_state_from_world_auto`] reads a body back through the
//! physics crate's public getters (`position_of` / `velocity_of` /
//! `mass` / `is_grounded`). Tests drive a live Rapier body through
//! the sink end to end (top-down movement, platformer jump gated on
//! the world's own grounded query). The trait seam stays mockable:
//! [`InMemorySink`] is what unit tests and the editor preview use.

use engine_core::Vec3;
use input::{InputEvent, InputMap};
use physics::PhysicsWorld;
use serde::{Deserialize, Serialize};

/// Controller preset. A dropdown in the inspector / character panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControllerKind {
    /// Run + jump, gravity owned by physics. 2D or 3D side view.
    Platformer,
    /// 8-way movement, no gravity, no jump. Top-down games.
    TopDown,
    /// Move with one stick, aim/shoot with the other. Twin-stick shooter.
    TwinStick,
    /// Accelerate / brake / steer; heading follows speed. Driving games.
    Car,
}

impl ControllerKind {
    /// All presets, in dropdown order.
    pub fn all() -> &'static [ControllerKind] {
        &[
            ControllerKind::Platformer,
            ControllerKind::TopDown,
            ControllerKind::TwinStick,
            ControllerKind::Car,
        ]
    }

    pub fn label(&self) -> &'static str {
        match self {
            ControllerKind::Platformer => "Platformer",
            ControllerKind::TopDown => "Top-down",
            ControllerKind::TwinStick => "Twin-stick shooter",
            ControllerKind::Car => "Car",
        }
    }

    /// Default tuning for this preset.
    pub fn default_params(&self) -> ControllerParams {
        match self {
            ControllerKind::Platformer => ControllerParams {
                speed: 8.0,
                jump_force: 12.0,
                acceleration: 40.0,
                turn_rate_deg: 0.0,
                drag: 8.0,
            },
            ControllerKind::TopDown => ControllerParams {
                speed: 6.0,
                jump_force: 0.0,
                acceleration: 30.0,
                turn_rate_deg: 0.0,
                drag: 10.0,
            },
            ControllerKind::TwinStick => ControllerParams {
                speed: 6.0,
                jump_force: 0.0,
                acceleration: 30.0,
                turn_rate_deg: 0.0,
                drag: 10.0,
            },
            ControllerKind::Car => ControllerParams {
                speed: 20.0,
                jump_force: 0.0,
                acceleration: 12.0,
                turn_rate_deg: 120.0,
                drag: 0.5,
            },
        }
    }
}

/// Tunable parameters. Every field is a plain number with a documented
/// range; the editor exposes them as sliders (clamped on input by
/// [`ControllerParams::clamped`]) and the project file stores them.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ControllerParams {
    /// Top speed in m/s. Range 0..=50.
    pub speed: f32,
    /// Upward velocity applied on jump in m/s. Range 0..=30.
    /// Platformer only; ignored by the other presets.
    pub jump_force: f32,
    /// How fast velocity approaches its target, m/s^2. Range 0..=100.
    pub acceleration: f32,
    /// Steering rate in degrees/second at full speed. Range 0..=720.
    /// Car only; ignored by the other presets.
    pub turn_rate_deg: f32,
    /// Velocity decay in 1/s when no input is held. Range 0..=10.
    pub drag: f32,
}

impl ControllerParams {
    /// Clamp every field into its documented range.
    pub fn clamped(&self) -> Self {
        fn finite_clamp(value: f32, min: f32, max: f32) -> f32 {
            if value.is_finite() {
                value.clamp(min, max)
            } else {
                min
            }
        }
        Self {
            speed: finite_clamp(self.speed, 0.0, 50.0),
            jump_force: finite_clamp(self.jump_force, 0.0, 30.0),
            acceleration: finite_clamp(self.acceleration, 0.0, 100.0),
            turn_rate_deg: finite_clamp(self.turn_rate_deg, 0.0, 720.0),
            drag: finite_clamp(self.drag, 0.0, 10.0),
        }
    }

    /// Names of the fields currently outside their range (empty = valid).
    pub fn out_of_range(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if !(0.0..=50.0).contains(&self.speed) {
            out.push("speed");
        }
        if !(0.0..=30.0).contains(&self.jump_force) {
            out.push("jump_force");
        }
        if !(0.0..=100.0).contains(&self.acceleration) {
            out.push("acceleration");
        }
        if !(0.0..=720.0).contains(&self.turn_rate_deg) {
            out.push("turn_rate_deg");
        }
        if !(0.0..=10.0).contains(&self.drag) {
            out.push("drag");
        }
        out
    }
}

/// One frame of input, already resolved from actions to axes/buttons.
/// Built from the input crate (see [`ControllerInput::from_input_events`])
/// or directly from action names ([`ControllerInput::from_actions`]).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ControllerInput {
    /// Move axis, -1..=1 on each component. X = right, Y = up/forward.
    pub move_x: f32,
    pub move_y: f32,
    /// Jump pressed this frame (edge-triggered: true only on the frame
    /// the button went down).
    pub jump: bool,
    /// Jump held down (for variable-height jumps; unused by the v0.1 presets).
    pub jump_held: bool,
    /// Attack / fire held.
    pub attack: bool,
    /// Aim axis, -1..=1 (twin-stick right stick). Zero = no aim input.
    pub aim_x: f32,
    pub aim_y: f32,
    /// Car: throttle held.
    pub accelerate: bool,
    /// Car: brake held.
    pub brake: bool,
}

impl Default for ControllerInput {
    fn default() -> Self {
        Self {
            move_x: 0.0,
            move_y: 0.0,
            jump: false,
            jump_held: false,
            attack: false,
            aim_x: 0.0,
            aim_y: 0.0,
            accelerate: false,
            brake: false,
        }
    }
}

impl ControllerInput {
    /// Build from the currently-held action names (the input crate's
    /// action vocabulary: `move_left`, `move_right`, `move_up`,
    /// `move_down`, `jump`, `attack`, `accelerate`, `brake`,
    /// `aim_up`, `aim_down`, `aim_left`, `aim_right`). `jump` here is
    /// treated as a fresh press; use [`from_input_events`] when the
    /// caller can tell press from hold.
    pub fn from_actions(actions: &[&str]) -> Self {
        let has = |a: &str| actions.contains(&a);
        let move_x = (if has("move_right") { 1.0 } else { 0.0 })
            - (if has("move_left") { 1.0 } else { 0.0 });
        let move_y =
            (if has("move_up") { 1.0 } else { 0.0 }) - (if has("move_down") { 1.0 } else { 0.0 });
        let aim_x =
            (if has("aim_right") { 1.0 } else { 0.0 }) - (if has("aim_left") { 1.0 } else { 0.0 });
        let aim_y =
            (if has("aim_up") { 1.0 } else { 0.0 }) - (if has("aim_down") { 1.0 } else { 0.0 });
        Self {
            move_x,
            move_y,
            jump: has("jump"),
            jump_held: has("jump"),
            attack: has("attack"),
            aim_x,
            aim_y,
            accelerate: has("accelerate"),
            brake: has("brake"),
        }
    }

    /// Build from live [`InputEvent`]s resolved against an [`InputMap`]
    /// (read-only use of the input crate: `action_triggered` only).
    /// An event with `pressed == true` counts as held this frame; the
    /// `jump` edge is true when a jump event arrived with `value >= 1.0`
    /// — callers that track press/release should set the edge
    /// themselves and use `from_actions` for the rest.
    pub fn from_input_events(map: &InputMap, events: &[InputEvent]) -> Self {
        let held = |action: &str| events.iter().any(|e| map.action_triggered(action, e));
        let mut actions: Vec<&str> = Vec::new();
        for (name, on) in [
            ("move_left", held("move_left")),
            ("move_right", held("move_right")),
            ("move_up", held("move_up")),
            ("move_down", held("move_down")),
            ("jump", held("jump")),
            ("attack", held("attack")),
            ("accelerate", held("accelerate")),
            ("brake", held("brake")),
            ("aim_up", held("aim_up")),
            ("aim_down", held("aim_down")),
            ("aim_left", held("aim_left")),
            ("aim_right", held("aim_right")),
        ] {
            if on {
                actions.push(name);
            }
        }
        let mut input = Self::from_actions(&actions);
        input.jump = events
            .iter()
            .any(|event| event.value >= 1.0 && map.action_triggered("jump", event));
        input
    }
}

/// The physics state a controller step reads. Built from a
/// [`PhysicsWorld`] with [`body_state_from_world`] (read-only), or by
/// hand in tests / by the runtime when the body is kinematic.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BodyState {
    pub position: Vec3,
    pub velocity: Vec3,
    /// True when the body is resting on something (platformer jump gate).
    pub grounded: bool,
    /// Facing in degrees: 0 = +X (east), 90 = +Y (north).
    pub facing_deg: f32,
    /// Body mass in kg (from `PhysicsProps::mass_kg`), used to turn
    /// acceleration into a force for the car preset.
    pub mass_kg: f32,
}

impl BodyState {
    pub fn at_rest(mass_kg: f32) -> Self {
        Self {
            position: Vec3::zero(),
            velocity: Vec3::zero(),
            grounded: true,
            facing_deg: 0.0,
            mass_kg,
        }
    }
}

/// Read a body's state from a live [`PhysicsWorld`] using its
/// public getters (`position_of` / `velocity_of`), with mass and
/// grounded supplied by the caller — for when the caller already
/// knows them (e.g. a kinematic body with no simulated mass, or the
/// app's own grounded derivation from collision events).
///
/// Prefer [`body_state_from_world_auto`] when the caller does not
/// already know the mass and grounded state: it reads both from the
/// world instead of taking them as parameters. Pass controller-owned
/// facing forward from the prior [`ControllerOutput::heading_deg`].
pub fn body_state_from_world(
    world: &PhysicsWorld,
    id: &str,
    mass_kg: f32,
    grounded: bool,
    facing_deg: f32,
) -> Option<BodyState> {
    Some(BodyState {
        position: world.position_of(id)?,
        velocity: world.velocity_of(id)?,
        grounded,
        facing_deg,
        mass_kg,
    })
}

/// Read a body's state from a live [`PhysicsWorld`] using only its
/// public getters: position and velocity as above, plus mass
/// ([`PhysicsWorld::mass`]) and grounded
/// ([`PhysicsWorld::is_grounded`]) straight from the simulation —
/// no scene lookup and no caller-supplied physics values. This is the read half
/// of the per-frame loop (`body_state_from_world_auto` → `step` →
/// `apply_output` to a [`PhysicsWorldSink`] → `PhysicsWorld::step`).
/// The caller supplies controller-owned `facing_deg`, carried forward
/// from the prior [`ControllerOutput::heading_deg`]. Start with 0.0
/// for a newly initialized controller.
pub fn body_state_from_world_auto(
    world: &PhysicsWorld,
    id: &str,
    facing_deg: f32,
) -> Option<BodyState> {
    Some(BodyState {
        position: world.position_of(id)?,
        velocity: world.velocity_of(id)?,
        grounded: world.is_grounded(id).unwrap_or(false),
        facing_deg,
        mass_kg: world.mass(id)?,
    })
}

/// What a controller step wants the physics body to do.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ControllerOutput {
    /// Desired linear velocity (m/s). The runtime sets the body to
    /// this velocity (see the [`PhysicsSink`] seam).
    pub velocity: Vec3,
    /// Additional force (N) to apply this frame, e.g. the car's engine
    /// force = mass * acceleration. Zero for the other presets.
    pub force: Vec3,
    /// New facing in degrees (0 = +X, 90 = +Y).
    pub heading_deg: f32,
    /// Whether the controller considers the body grounded after this step.
    pub grounded: bool,
    /// Attack / fire active this frame (twin-stick).
    pub attacking: bool,
    /// Horizontal speed magnitude (m/s), for HUD / animation.
    pub speed: f32,
}

fn move_toward(current: f32, target: f32, max_delta: f32) -> f32 {
    let diff = target - current;
    if diff.abs() <= max_delta {
        target
    } else {
        current + max_delta * diff.signum()
    }
}

fn finite_axis(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

fn normalise(x: f32, y: f32) -> (f32, f32) {
    let x = finite_axis(x);
    let y = finite_axis(y);
    let len = (x * x + y * y).sqrt();
    if len > 1e-6 {
        (x / len, y / len)
    } else {
        (0.0, 0.0)
    }
}

fn heading_of(x: f32, y: f32) -> f32 {
    y.atan2(x).to_degrees()
}

/// One controller tick. Pure: reads `state` + `input`, returns the
/// velocity/force the body should have. `dt` is seconds (clamped to
/// 0..=0.1; a non-positive dt returns the current velocity unchanged).
/// Gravity is NOT applied here — physics owns it; the platformer only
/// overwrites the vertical velocity on a jump.
pub fn step(
    kind: ControllerKind,
    params: ControllerParams,
    input: ControllerInput,
    state: BodyState,
    dt: f32,
) -> ControllerOutput {
    let params = params.clamped();
    if !dt.is_finite() || dt <= 0.0 {
        return ControllerOutput {
            velocity: state.velocity,
            force: Vec3::zero(),
            heading_deg: state.facing_deg,
            grounded: state.grounded,
            attacking: input.attack,
            speed: (state.velocity.x * state.velocity.x + state.velocity.y * state.velocity.y)
                .sqrt(),
        };
    }
    let dt = dt.clamp(0.0, 0.1);
    match kind {
        ControllerKind::Platformer => {
            let move_x = finite_axis(input.move_x);
            let target_vx = move_x * params.speed;
            let rate = if move_x.abs() > 0.01 {
                params.acceleration
            } else {
                // No input: decelerate (friction) at the drag rate
                // scaled to the acceleration, so the character stops.
                params.acceleration.max(params.drag * params.speed)
            };
            let vx = move_toward(state.velocity.x, target_vx, rate * dt);
            let mut vy = state.velocity.y;
            let jumped = input.jump && state.grounded && params.jump_force > 0.0;
            if jumped {
                vy = params.jump_force;
            }
            let heading = if move_x > 0.01 {
                0.0
            } else if move_x < -0.01 {
                180.0
            } else {
                state.facing_deg
            };
            ControllerOutput {
                velocity: Vec3::new(vx, vy, 0.0),
                force: Vec3::zero(),
                heading_deg: heading,
                grounded: state.grounded && !jumped,
                attacking: input.attack,
                speed: vx.abs(),
            }
        }
        ControllerKind::TopDown => {
            let move_x = finite_axis(input.move_x);
            let move_y = finite_axis(input.move_y);
            let (dx, dy) = normalise(move_x, move_y);
            let target = (dx * params.speed, dy * params.speed);
            let vx = move_toward(state.velocity.x, target.0, params.acceleration * dt);
            let vy = move_toward(state.velocity.y, target.1, params.acceleration * dt);
            let (vx, vy) = if move_x.abs() < 0.01 && move_y.abs() < 0.01 {
                // No input: decay toward rest at the drag rate.
                let decay = (1.0 - params.drag * dt).max(0.0);
                (state.velocity.x * decay, state.velocity.y * decay)
            } else {
                (vx, vy)
            };
            let heading = if dx != 0.0 || dy != 0.0 {
                heading_of(dx, dy)
            } else {
                state.facing_deg
            };
            ControllerOutput {
                velocity: Vec3::new(vx, vy, 0.0),
                force: Vec3::zero(),
                heading_deg: heading,
                grounded: true,
                attacking: input.attack,
                speed: (vx * vx + vy * vy).sqrt(),
            }
        }
        ControllerKind::TwinStick => {
            // Movement is top-down; aiming is independent.
            let moved = step(ControllerKind::TopDown, params, input, state, dt);
            let (ax, ay) = normalise(input.aim_x, input.aim_y);
            let heading = if ax != 0.0 || ay != 0.0 {
                heading_of(ax, ay)
            } else {
                moved.heading_deg
            };
            ControllerOutput {
                heading_deg: heading,
                attacking: input.attack,
                ..moved
            }
        }
        ControllerKind::Car => {
            let facing_rad = state.facing_deg.to_radians();
            let (fx, fy) = (facing_rad.cos(), facing_rad.sin());
            // Signed forward speed.
            let mut speed_scalar = state.velocity.x * fx + state.velocity.y * fy;
            if input.accelerate {
                speed_scalar += params.acceleration * dt;
            }
            if input.brake {
                speed_scalar -= params.acceleration * 2.0 * dt;
            }
            // Drag, then clamp: forward to top speed, reverse to 40%.
            speed_scalar *= (1.0 - params.drag * dt).max(0.0);
            speed_scalar = speed_scalar.clamp(-params.speed * 0.4, params.speed);
            // Steering only works while moving, and scales with speed.
            let speed_factor = if params.speed > 0.0 {
                (speed_scalar / params.speed).clamp(-1.0, 1.0)
            } else {
                0.0
            };
            let heading = state.facing_deg
                + params.turn_rate_deg * finite_axis(input.move_x) * speed_factor * dt;
            let heading_rad = heading.to_radians();
            let velocity = Vec3::new(
                heading_rad.cos() * speed_scalar,
                heading_rad.sin() * speed_scalar,
                0.0,
            );
            ControllerOutput {
                velocity,
                force: Vec3::zero(),
                heading_deg: heading,
                grounded: true,
                attacking: input.attack,
                speed: speed_scalar.abs(),
            }
        }
    }
}

/// Where a controller output goes. [`PhysicsWorldSink`] is the live
/// implementation (a real `PhysicsWorld`); tests and headless runs use
/// [`InMemorySink`]. The trait is the seam either way: controller
/// math is tested against the mock, live driving against the real
/// world, and neither side knows about the other.
pub trait PhysicsSink {
    fn set_linear_velocity(&mut self, id: &str, velocity: Vec3);
    fn apply_force(&mut self, id: &str, force: Vec3);
}

/// Apply a controller output to a sink: always set the velocity, and
/// write the force every frame, including zero to clear any prior force.
pub fn apply_output(sink: &mut dyn PhysicsSink, id: &str, output: ControllerOutput) {
    sink.set_linear_velocity(id, output.velocity);
    sink.apply_force(id, output.force);
}

/// Live sink: drives a real [`PhysicsWorld`] through the physics
/// crate's public setters. `set_linear_velocity` is a plain write.
/// `apply_force` is per-frame **set** semantics, not add, but it is
/// set for the *controller's own* force only: it delegates to
/// `PhysicsWorld::apply_controller_force`, which tracks the last
/// force applied to each body in the world and subtracts just that
/// one before applying this frame's force, because Rapier user
/// forces persist until reset — adding a controller's per-frame
/// force on top of last frame's would accumulate without bound.
/// Forces from other sources (an explosion applied directly to the
/// world, a script, another controller) are left intact: the sink
/// never calls `reset_forces`.
///
/// The bookkeeping lives in the world, not in the sink, on purpose:
/// the sink is built fresh every frame (build it, `apply_output`,
/// drop it, then `world.step(dt)`), so a per-sink record would
/// forget the last force at the end of the frame and the next frame
/// would stack a new force on top of the old one. See
/// `apply_controller_force` for the two documented assumptions
/// (one controller per body; no external `reset_forces` on a driven
/// body between frames).
pub struct PhysicsWorldSink<'a> {
    world: &'a mut PhysicsWorld,
}

impl<'a> PhysicsWorldSink<'a> {
    /// Borrow a world for driving. The borrow ends when the sink is
    /// dropped, so a typical frame is: build the sink, `apply_output`,
    /// drop it, then `world.step(dt)`.
    pub fn new(world: &'a mut PhysicsWorld) -> Self {
        Self { world }
    }
}

impl PhysicsSink for PhysicsWorldSink<'_> {
    fn set_linear_velocity(&mut self, id: &str, velocity: Vec3) {
        self.world.set_linear_velocity(id, velocity);
    }

    fn apply_force(&mut self, id: &str, force: Vec3) {
        // Set semantics for the controller's own force only — see
        // `PhysicsWorld::apply_controller_force`. External forces
        // survive; the world's per-body record is updated here.
        let _ = self.world.apply_controller_force(id, force);
    }
}

/// Headless sink for tests and for the editor's preview: records the
/// last velocity/force per object id.
#[derive(Debug, Default)]
pub struct InMemorySink {
    pub velocities: std::collections::HashMap<String, Vec3>,
    pub forces: std::collections::HashMap<String, Vec3>,
}

impl PhysicsSink for InMemorySink {
    fn set_linear_velocity(&mut self, id: &str, velocity: Vec3) {
        self.velocities.insert(id.to_string(), velocity);
    }

    fn apply_force(&mut self, id: &str, force: Vec3) {
        self.forces.insert(id.to_string(), force);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::{GameObject, ObjectKind, Scene, Shape};
    use input::{InputCode, InputMap};

    fn platformer_params() -> ControllerParams {
        ControllerKind::Platformer.default_params()
    }

    #[test]
    fn platformer_jump_produces_upward_velocity_when_grounded() {
        let state = BodyState::at_rest(1.0);
        let input = ControllerInput {
            jump: true,
            jump_held: true,
            ..Default::default()
        };
        let out = step(
            ControllerKind::Platformer,
            platformer_params(),
            input,
            state,
            1.0 / 60.0,
        );
        assert!(
            (out.velocity.y - 12.0).abs() < f32::EPSILON,
            "jump force is the default 12 m/s"
        );
        assert!(out.velocity.y > 0.0);
        assert!(!out.grounded, "jump leaves the ground");
    }

    #[test]
    fn non_finite_dt_preserves_controller_state() {
        let state = BodyState::at_rest(1.0);
        let input = ControllerInput {
            move_x: 1.0,
            ..Default::default()
        };
        let out = step(
            ControllerKind::Platformer,
            platformer_params(),
            input,
            state,
            f32::NAN,
        );
        assert_eq!(out.velocity, state.velocity);
        assert!(out.speed.is_finite());
    }

    #[test]
    fn platformer_zero_force_jump_keeps_grounded_state() {
        let state = BodyState::at_rest(1.0);
        let params = ControllerParams {
            jump_force: 0.0,
            ..platformer_params()
        };
        let input = ControllerInput {
            jump: true,
            ..Default::default()
        };
        let out = step(ControllerKind::Platformer, params, input, state, 1.0 / 60.0);
        assert_eq!(out.velocity.y, state.velocity.y);
        assert!(
            out.grounded,
            "no jump occurred, so the character remains grounded"
        );
    }

    #[test]
    fn platformer_cannot_jump_while_airborne() {
        let mut state = BodyState::at_rest(1.0);
        state.grounded = false;
        state.velocity = Vec3::new(0.0, -3.0, 0.0);
        let input = ControllerInput {
            jump: true,
            ..Default::default()
        };
        let out = step(
            ControllerKind::Platformer,
            platformer_params(),
            input,
            state,
            1.0 / 60.0,
        );
        assert!(
            (out.velocity.y - -3.0).abs() < f32::EPSILON,
            "vertical velocity untouched mid-air"
        );
    }

    #[test]
    fn platformer_moves_toward_input_speed_and_stops_without_input() {
        let params = platformer_params();
        let mut state = BodyState::at_rest(1.0);
        let input = ControllerInput {
            move_x: 1.0,
            ..Default::default()
        };
        let mut out = step(ControllerKind::Platformer, params, input, state, 1.0 / 60.0);
        assert!(out.velocity.x > 0.0 && out.velocity.x <= 8.0);
        // Hold right for a full second: reaches top speed.
        state.velocity = out.velocity;
        for _ in 0..59 {
            out = step(ControllerKind::Platformer, params, input, state, 1.0 / 60.0);
            state.velocity = out.velocity;
        }
        assert!(
            (out.velocity.x - 8.0).abs() < 0.01,
            "reaches 8 m/s, got {}",
            out.velocity.x
        );
        // Release: comes to rest.
        let idle = ControllerInput::default();
        for _ in 0..120 {
            out = step(ControllerKind::Platformer, params, idle, state, 1.0 / 60.0);
            state.velocity = out.velocity;
        }
        assert!(out.velocity.x.abs() < 0.01, "stops, got {}", out.velocity.x);
        assert_eq!(out.heading_deg, 0.0, "facing right after moving right");
    }

    #[test]
    fn platformer_non_finite_move_axis_is_neutral() {
        let params = platformer_params();
        let mut state = BodyState::at_rest(1.0);
        state.velocity = Vec3::new(2.0, 1.0, 0.0);
        state.facing_deg = 30.0;
        let nan_input = ControllerInput {
            move_x: f32::NAN,
            ..Default::default()
        };
        let neutral = ControllerInput::default();
        let out = step(
            ControllerKind::Platformer,
            params,
            nan_input,
            state,
            1.0 / 60.0,
        );
        let expected = step(
            ControllerKind::Platformer,
            params,
            neutral,
            state,
            1.0 / 60.0,
        );
        assert_eq!(out, expected, "NaN movement is neutral");
        assert!(
            out.velocity.x.is_finite() && out.velocity.y.is_finite() && out.velocity.z.is_finite()
        );
        assert!(out.force.x.is_finite() && out.force.y.is_finite() && out.force.z.is_finite());
        assert!(out.heading_deg.is_finite() && out.speed.is_finite());
    }

    #[test]
    fn top_down_step_moves_toward_input_direction() {
        let params = ControllerKind::TopDown.default_params();
        let mut state = BodyState::at_rest(1.0);
        let input = ControllerInput {
            move_x: 1.0,
            move_y: 1.0,
            ..Default::default()
        };
        // Hold diagonal for 1s at 60 Hz.
        let mut out = step(ControllerKind::TopDown, params, input, state, 1.0 / 60.0);
        for _ in 0..59 {
            state.velocity = out.velocity;
            out = step(ControllerKind::TopDown, params, input, state, 1.0 / 60.0);
        }
        // Diagonal is normalised: speed is 6, not 6*sqrt(2).
        assert!(
            (out.speed - 6.0).abs() < 0.01,
            "diagonal speed is capped, got {}",
            out.speed
        );
        assert!(
            (out.velocity.x - out.velocity.y).abs() < 0.01,
            "45-degree diagonal"
        );
        assert!((out.heading_deg - 45.0).abs() < 0.01);
        // No input decays to rest.
        state.velocity = out.velocity;
        let idle = ControllerInput::default();
        for _ in 0..60 {
            out = step(ControllerKind::TopDown, params, idle, state, 1.0 / 60.0);
            state.velocity = out.velocity;
        }
        assert!(out.speed < 0.01, "drag stops it, got {}", out.speed);
    }

    #[test]
    fn top_down_non_finite_move_axis_is_neutral() {
        let params = ControllerKind::TopDown.default_params();
        let mut state = BodyState::at_rest(1.0);
        state.velocity = Vec3::new(3.0, 0.0, 0.0);
        let nan_input = ControllerInput {
            move_x: f32::NAN,
            ..Default::default()
        };
        let neutral = ControllerInput::default();

        let out = step(
            ControllerKind::TopDown,
            params,
            nan_input,
            state,
            1.0 / 60.0,
        );
        let expected = step(ControllerKind::TopDown, params, neutral, state, 1.0 / 60.0);

        assert_eq!(out, expected, "NaN movement is neutral");
        assert!(out.velocity.x.is_finite() && out.velocity.y.is_finite());
        assert!(out.heading_deg.is_finite() && out.speed.is_finite());
    }

    #[test]
    fn twin_stick_heading_follows_aim_not_movement() {
        let params = ControllerKind::TwinStick.default_params();
        let state = BodyState::at_rest(1.0);
        let input = ControllerInput {
            move_x: 1.0,
            aim_x: 0.0,
            aim_y: 1.0,
            attack: true,
            ..Default::default()
        };
        let out = step(ControllerKind::TwinStick, params, input, state, 1.0 / 60.0);
        assert!(out.velocity.x > 0.0, "still moves right");
        assert!(
            (out.heading_deg - 90.0).abs() < 0.01,
            "aims up while moving right"
        );
        assert!(out.attacking);
    }

    #[test]
    fn car_step_respects_turn_rate_and_only_steers_while_moving() {
        let params = ControllerKind::Car.default_params(); // turn 120 deg/s, top speed 20
        let mut state = BodyState::at_rest(1.0);
        // Stationary: steering does nothing.
        let steer = ControllerInput {
            move_x: 1.0,
            ..Default::default()
        };
        let out = step(ControllerKind::Car, params, steer, state, 1.0 / 60.0);
        assert_eq!(out.heading_deg, 0.0, "a parked car does not turn");
        assert_eq!(out.speed, 0.0);
        // Accelerate for 3s at 60 Hz: reaches near top speed.
        let drive = ControllerInput {
            accelerate: true,
            ..Default::default()
        };
        let mut out = step(ControllerKind::Car, params, drive, state, 1.0 / 60.0);
        for _ in 0..179 {
            state.velocity = out.velocity;
            state.facing_deg = out.heading_deg;
            out = step(ControllerKind::Car, params, drive, state, 1.0 / 60.0);
        }
        assert!(out.speed > 10.0, "accelerates, got {}", out.speed);
        state.velocity = out.velocity;
        state.facing_deg = out.heading_deg;
        let steer_drive = ControllerInput {
            accelerate: true,
            move_x: 1.0,
            ..Default::default()
        };
        out = step(ControllerKind::Car, params, steer_drive, state, 1.0 / 60.0);
        for _ in 0..59 {
            state.velocity = out.velocity;
            state.facing_deg = out.heading_deg;
            out = step(ControllerKind::Car, params, steer_drive, state, 1.0 / 60.0);
        }
        // One second of full steering at near-full speed: near 120 deg.
        assert!(
            (out.heading_deg - 120.0).abs() < 30.0,
            "turns ~120 deg/s at speed, got {}",
            out.heading_deg
        );
        // Acceleration is integrated into velocity; do not apply it again as force.
        assert_eq!(out.force, Vec3::zero());
    }

    #[test]
    fn car_non_finite_move_axis_is_neutral() {
        let params = ControllerKind::Car.default_params();
        let mut state = BodyState::at_rest(1.0);
        state.velocity = Vec3::new(5.0, 0.0, 0.0);
        state.facing_deg = 15.0;
        let nan_input = ControllerInput {
            move_x: f32::NAN,
            ..Default::default()
        };
        let neutral = ControllerInput::default();
        let out = step(ControllerKind::Car, params, nan_input, state, 1.0 / 60.0);
        let expected = step(ControllerKind::Car, params, neutral, state, 1.0 / 60.0);
        assert_eq!(out, expected, "NaN steering is neutral");
        assert!(
            out.velocity.x.is_finite() && out.velocity.y.is_finite() && out.velocity.z.is_finite()
        );
        assert!(out.force.x.is_finite() && out.force.y.is_finite() && out.force.z.is_finite());
        assert!(out.heading_deg.is_finite() && out.speed.is_finite());
    }

    #[test]
    fn car_brake_and_reverse_limit() {
        let params = ControllerKind::Car.default_params();
        let mut state = BodyState::at_rest(1.0);
        state.velocity = Vec3::new(20.0, 0.0, 0.0); // at top speed, facing east
        let brake = ControllerInput {
            brake: true,
            ..Default::default()
        };
        let mut out = step(ControllerKind::Car, params, brake, state, 1.0 / 60.0);
        assert!(out.speed < 20.0, "braking slows the car, got {}", out.speed);
        // Hold brake for 5s at 60 Hz: reverse is capped at 40% of top speed (8 m/s).
        let mut s = state;
        for _ in 0..300 {
            s.velocity = out.velocity;
            s.facing_deg = out.heading_deg;
            out = step(ControllerKind::Car, params, brake, s, 1.0 / 60.0);
        }
        assert!(
            out.speed <= 8.0 + 0.01,
            "reverse capped at 8 m/s, got {}",
            out.speed
        );
        assert!(
            out.velocity.x < 0.0,
            "actually reversing, got {:?}",
            out.velocity
        );
    }

    #[test]
    fn preset_and_params_serde_round_trip() {
        let kind = ControllerKind::Car;
        let json = serde_json::to_string(&kind).unwrap();
        assert_eq!(json, "\"car\"");
        assert_eq!(serde_json::from_str::<ControllerKind>(&json).unwrap(), kind);
        let params = ControllerKind::TwinStick.default_params();
        let back: ControllerParams =
            serde_json::from_str(&serde_json::to_string(&params).unwrap()).unwrap();
        assert_eq!(back, params);
    }

    #[test]
    fn params_clamp_to_documented_ranges() {
        let wild = ControllerParams {
            speed: 999.0,
            jump_force: -5.0,
            acceleration: 500.0,
            turn_rate_deg: 900.0,
            drag: -1.0,
        };
        assert_eq!(
            wild.out_of_range(),
            vec![
                "speed",
                "jump_force",
                "acceleration",
                "turn_rate_deg",
                "drag"
            ]
        );
        let c = wild.clamped();
        assert_eq!(c.speed, 50.0);
        assert_eq!(c.jump_force, 0.0);
        assert_eq!(c.acceleration, 100.0);
        assert_eq!(c.turn_rate_deg, 720.0);
        assert_eq!(c.drag, 0.0);
        assert!(ControllerKind::Platformer
            .default_params()
            .out_of_range()
            .is_empty());

        let nan_speed = ControllerParams {
            speed: f32::NAN,
            ..ControllerKind::TopDown.default_params()
        };
        let out = step(
            ControllerKind::TopDown,
            nan_speed,
            ControllerInput {
                move_x: 1.0,
                ..Default::default()
            },
            BodyState::at_rest(1.0),
            1.0 / 60.0,
        );
        assert!(out.velocity.x.is_finite() && out.velocity.y.is_finite());
        assert!(out.speed.is_finite());
    }

    #[test]
    fn input_from_actions_and_from_input_events_agree() {
        let from_actions = ControllerInput::from_actions(&["move_right", "jump"]);
        assert_eq!(from_actions.move_x, 1.0);
        assert!(from_actions.jump);
        let map = InputMap::default(); // Space = jump, D = move_right
        let events = vec![
            InputEvent {
                code: InputCode::Key("D".into()),
                device_id: None,
                pressed: true,
                value: 1.0,
            },
            InputEvent {
                code: InputCode::Key("Space".into()),
                device_id: None,
                pressed: true,
                value: 1.0,
            },
        ];
        let from_events = ControllerInput::from_input_events(&map, &events);
        assert_eq!(from_events.move_x, 1.0);
        assert!(from_events.jump);
        // An unbound key triggers nothing.
        let other = vec![InputEvent {
            code: InputCode::Key("Q".into()),
            device_id: None,
            pressed: true,
            value: 1.0,
        }];
        let none = ControllerInput::from_input_events(&map, &other);
        assert_eq!(none, ControllerInput::default());
    }

    #[test]
    fn body_state_reads_from_a_real_physics_world() {
        let mut scene = Scene {
            name: "Test".to_string(),
            objects: vec![],
            events: vec![],
            active_camera_id: None,
            background: [0.0, 0.0, 0.0],
            lighting_quality: Default::default(),
            frame_gen: Default::default(),
            respawn_point: None,
        };
        let mut obj = GameObject::sprite_2d("obj-hero", "Hero", "sprites/hero.png");
        obj.physics.enabled = true;
        obj.physics.mass_kg = 2.0;
        scene.objects.push(obj);
        let world = PhysicsWorld::from_scene(&scene);
        let state = body_state_from_world(&world, "obj-hero", 2.0, true, 0.0).unwrap();
        assert_eq!(state.position, Vec3::zero());
        assert_eq!(state.velocity, Vec3::zero());
        assert!((state.mass_kg - 2.0).abs() < f32::EPSILON);
        assert!(body_state_from_world(&world, "obj-nope", 1.0, true, 0.0).is_none());
    }

    #[test]
    fn body_state_auto_reads_mass_and_grounded_from_the_world() {
        // A box resting on the ground: mass and grounded both come
        // from the simulation, not from caller-supplied values.
        let mut ground = GameObject::model_3d("ground", "Ground", "");
        ground.kind = ObjectKind::Box3d;
        ground.asset = None;
        ground.position = Vec3::new(0.0, -0.5, 0.0);
        ground.scale = Vec3::new(20.0, 1.0, 20.0);
        ground.physics.enabled = true;
        ground.physics.is_static = true;
        ground.physics.shape = Shape::Box;
        ground.physics.friction = 0.8;
        let mut hero = GameObject::model_3d("hero", "Hero", "");
        hero.kind = ObjectKind::Box3d;
        hero.asset = None;
        hero.position = Vec3::new(0.0, 5.0, 0.0);
        hero.scale = Vec3::new(1.0, 1.0, 1.0);
        hero.physics.enabled = true;
        hero.physics.mass_kg = 2.0;
        hero.physics.shape = Shape::Box;
        let scene = Scene {
            name: "Test".to_string(),
            objects: vec![ground, hero],
            events: vec![],
            active_camera_id: None,
            background: [0.0, 0.0, 0.0],
            lighting_quality: Default::default(),
            frame_gen: Default::default(),
            respawn_point: None,
        };
        let mut world = PhysicsWorld::from_scene(&scene);
        // Mid-air at first: not grounded.
        let falling = body_state_from_world_auto(&world, "hero", 0.0).unwrap();
        assert!(!falling.grounded, "mid-air is not grounded");
        assert!(
            (falling.mass_kg - 2.0).abs() < 0.01,
            "mass from the world: {}",
            falling.mass_kg
        );
        // Resting after 3 s: grounded, same mass.
        for _ in 0..180 {
            world.step(1.0 / 60.0);
        }
        let resting = body_state_from_world_auto(&world, "hero", 0.0).unwrap();
        assert!(resting.grounded, "resting on the ground is grounded");
        assert!((resting.mass_kg - 2.0).abs() < 0.01);
        assert!(body_state_from_world_auto(&world, "nope", 0.0).is_none());
    }

    #[test]
    fn auto_reader_preserves_car_heading_across_live_frames() {
        let mut car = GameObject::sprite_2d("car", "Car", "");
        car.physics.enabled = true;
        car.physics.mass_kg = 1.0;
        car.physics.gravity_scale = 0.0;
        let scene = Scene {
            name: "Test".to_string(),
            objects: vec![car],
            events: vec![],
            active_camera_id: None,
            background: [0.0, 0.0, 0.0],
            lighting_quality: Default::default(),
            frame_gen: Default::default(),
            respawn_point: None,
        };
        let mut world = PhysicsWorld::from_scene(&scene);
        world.set_gravity(Vec3::zero());
        assert!(world.set_linear_velocity("car", Vec3::new(20.0, 0.0, 0.0)));

        let params = ControllerParams {
            drag: 0.0,
            ..ControllerKind::Car.default_params()
        };
        let input = ControllerInput {
            move_x: 1.0,
            accelerate: true,
            ..Default::default()
        };
        let dt = 1.0 / 60.0;
        let mut facing_deg = 0.0;
        for _ in 0..60 {
            let state = body_state_from_world_auto(&world, "car", facing_deg).expect("car state");
            assert_eq!(state.facing_deg, facing_deg);
            let output = step(ControllerKind::Car, params, input, state, dt);
            facing_deg = output.heading_deg;
            apply_output(&mut PhysicsWorldSink::new(&mut world), "car", output);
            world.step(dt);
        }
        assert!(
            facing_deg > 100.0,
            "car heading should accumulate across frames, got {facing_deg}°"
        );
    }

    #[test]
    fn top_down_controller_drives_a_live_physics_body_through_the_sink() {
        // Zero-gravity top-down scene: one hero sprite, held right for
        // 1 s through the real sink. The body must actually move.
        let mut scene = Scene {
            name: "Test".to_string(),
            objects: vec![],
            events: vec![],
            active_camera_id: None,
            background: [0.0, 0.0, 0.0],
            lighting_quality: Default::default(),
            frame_gen: Default::default(),
            respawn_point: None,
        };
        let mut hero = GameObject::sprite_2d("hero", "Hero", "sprites/hero.png");
        hero.physics.enabled = true;
        hero.physics.mass_kg = 1.0;
        hero.physics.gravity_scale = 0.0;
        scene.objects.push(hero);
        let mut world = PhysicsWorld::from_scene(&scene);
        world.set_gravity(Vec3::zero());
        let start = world.position_of("hero").expect("hero body");
        let params = ControllerKind::TopDown.default_params();
        let input = ControllerInput {
            move_x: 1.0,
            ..Default::default()
        };
        let dt = 1.0 / 60.0;
        let mut facing_deg = 0.0;
        for _ in 0..60 {
            let state = body_state_from_world_auto(&world, "hero", facing_deg).expect("hero state");
            let out = step(ControllerKind::TopDown, params, input, state, dt);
            facing_deg = out.heading_deg;
            {
                let mut sink = PhysicsWorldSink::new(&mut world);
                apply_output(&mut sink, "hero", out);
            }
            world.step(dt);
        }
        let end = world.position_of("hero").expect("hero body");
        assert!(
            end.x - start.x > 3.0,
            "hero did not move right through the sink: {start:?} -> {end:?}"
        );
        assert!(end.y.abs() < 0.1, "no vertical drift: {end:?}");
        let v = world.velocity_of("hero").expect("hero velocity");
        assert!(
            (v.x - 6.0).abs() < 0.1,
            "at top speed 6 m/s after 1 s of input, got {v:?}"
        );
    }

    #[test]
    fn platformer_jump_drives_a_live_body_gated_on_world_grounded() {
        // Full loop: the world's own grounded query gates the jump,
        // the sink writes the jump velocity, Rapier moves the body.
        let mut ground = GameObject::model_3d("ground", "Ground", "");
        ground.kind = ObjectKind::Box3d;
        ground.asset = None;
        ground.position = Vec3::new(0.0, -0.5, 0.0);
        ground.scale = Vec3::new(20.0, 1.0, 20.0);
        ground.physics.enabled = true;
        ground.physics.is_static = true;
        ground.physics.shape = Shape::Box;
        ground.physics.friction = 0.8;
        let mut hero = GameObject::model_3d("hero", "Hero", "");
        hero.kind = ObjectKind::Box3d;
        hero.asset = None;
        hero.position = Vec3::new(0.0, 5.0, 0.0);
        hero.scale = Vec3::new(1.0, 1.0, 1.0);
        hero.physics.enabled = true;
        hero.physics.mass_kg = 2.0;
        hero.physics.shape = Shape::Box;
        let scene = Scene {
            name: "Test".to_string(),
            objects: vec![ground, hero],
            events: vec![],
            active_camera_id: None,
            background: [0.0, 0.0, 0.0],
            lighting_quality: Default::default(),
            frame_gen: Default::default(),
            respawn_point: None,
        };
        let mut world = PhysicsWorld::from_scene(&scene);
        for _ in 0..120 {
            world.step(1.0 / 60.0); // land and rest
        }
        let rest = world.position_of("hero").expect("hero body");
        assert!(
            (rest.y - 0.5).abs() < 0.06,
            "hero did not land and rest: y={}",
            rest.y
        );
        let params = ControllerKind::Platformer.default_params();
        let dt = 1.0 / 60.0;
        let mut facing_deg = 0.0;
        for frame in 0..30 {
            let state = body_state_from_world_auto(&world, "hero", facing_deg).expect("hero state");
            if frame == 0 {
                assert!(state.grounded, "jump gate: world says grounded at rest");
            }
            let input = ControllerInput {
                jump: frame == 0, // edge-triggered: only the first frame
                ..Default::default()
            };
            let out = step(ControllerKind::Platformer, params, input, state, dt);
            facing_deg = out.heading_deg;
            if frame == 0 {
                assert!(
                    (out.velocity.y - 12.0).abs() < f32::EPSILON,
                    "jump velocity is the 12 m/s default, got {}",
                    out.velocity.y
                );
            }
            {
                let mut sink = PhysicsWorldSink::new(&mut world);
                apply_output(&mut sink, "hero", out);
            }
            world.step(dt);
        }
        let jumped = world.position_of("hero").expect("hero body");
        assert!(
            jumped.y > 1.5,
            "hero did not leave the ground after the jump: y={}",
            jumped.y
        );
    }

    #[test]
    fn physics_world_sink_force_is_per_frame_not_accumulating() {
        // A controller re-issues its force every frame; the live sink
        // must not let Rapier's persistent user force stack it up.
        // 3D box, mass 2 kg, zero gravity, 20 N for two "frames".
        let mut hero = GameObject::model_3d("hero", "Hero", "");
        hero.kind = ObjectKind::Box3d;
        hero.asset = None;
        hero.position = Vec3::zero();
        hero.scale = Vec3::new(1.0, 1.0, 1.0);
        hero.physics.enabled = true;
        hero.physics.mass_kg = 2.0;
        hero.physics.shape = Shape::Box;
        let scene = Scene {
            name: "Test".to_string(),
            objects: vec![hero],
            events: vec![],
            active_camera_id: None,
            background: [0.0, 0.0, 0.0],
            lighting_quality: Default::default(),
            frame_gen: Default::default(),
            respawn_point: None,
        };
        let mut world = PhysicsWorld::from_scene(&scene);
        world.set_gravity(Vec3::zero());
        {
            let mut sink = PhysicsWorldSink::new(&mut world);
            sink.apply_force("hero", Vec3::new(20.0, 0.0, 0.0));
            sink.apply_force("hero", Vec3::new(20.0, 0.0, 0.0));
        }
        world.step(world.timestep); // one 1/60 s tick
        let v = world.velocity_of("hero").expect("hero velocity");
        assert!(
            (v.x - 10.0 / 60.0).abs() < 0.02,
            "two sink force calls = one frame of 20 N on 2 kg (a=10), got {v:?}"
        );
    }

    #[test]
    fn zero_controller_force_clears_prior_force_on_live_body() {
        let mut hero = GameObject::model_3d("hero", "Hero", "");
        hero.kind = ObjectKind::Box3d;
        hero.asset = None;
        hero.scale = Vec3::new(1.0, 1.0, 1.0);
        hero.physics.enabled = true;
        hero.physics.mass_kg = 2.0;
        hero.physics.shape = Shape::Box;
        let scene = Scene {
            name: "Test".to_string(),
            objects: vec![hero],
            events: vec![],
            active_camera_id: None,
            background: [0.0, 0.0, 0.0],
            lighting_quality: Default::default(),
            frame_gen: Default::default(),
            respawn_point: None,
        };
        let mut world = PhysicsWorld::from_scene(&scene);
        world.set_gravity(Vec3::zero());
        let dt = world.timestep;
        {
            let mut sink = PhysicsWorldSink::new(&mut world);
            apply_output(
                &mut sink,
                "hero",
                ControllerOutput {
                    velocity: Vec3::zero(),
                    force: Vec3::new(20.0, 0.0, 0.0),
                    heading_deg: 0.0,
                    grounded: false,
                    attacking: false,
                    speed: 0.0,
                },
            );
        }
        world.step(dt);
        let after_force = world.velocity_of("hero").unwrap().x;
        assert!(after_force > 0.0);
        {
            let velocity = world.velocity_of("hero").unwrap();
            let mut sink = PhysicsWorldSink::new(&mut world);
            apply_output(
                &mut sink,
                "hero",
                ControllerOutput {
                    velocity,
                    force: Vec3::zero(),
                    heading_deg: 0.0,
                    grounded: false,
                    attacking: false,
                    speed: 0.0,
                },
            );
        }
        world.step(dt);
        let after_zero = world.velocity_of("hero").unwrap().x;
        assert!(
            (after_zero - after_force).abs() < 0.02,
            "zero force should stop acceleration, velocities {after_force} -> {after_zero}"
        );
    }

    #[test]
    fn external_force_survives_controller_frames() {
        // An explosion force applied directly to the world must not
        // be cleared by the controller sink: the sink subtracts only
        // its own last force. 2 kg box, zero gravity, explosion
        // 20 N + controller 10 N for 1 s -> a = 15 m/s^2, v = 15 m/s
        // (under the old reset_forces behaviour it would be 5 m/s).
        let mut hero = GameObject::model_3d("hero", "Hero", "");
        hero.kind = ObjectKind::Box3d;
        hero.asset = None;
        hero.scale = Vec3::new(1.0, 1.0, 1.0);
        hero.physics.enabled = true;
        hero.physics.mass_kg = 2.0;
        hero.physics.shape = Shape::Box;
        let scene = Scene {
            name: "Test".to_string(),
            objects: vec![hero],
            events: vec![],
            active_camera_id: None,
            background: [0.0, 0.0, 0.0],
            lighting_quality: Default::default(),
            frame_gen: Default::default(),
            respawn_point: None,
        };
        let mut world = PhysicsWorld::from_scene(&scene);
        world.set_gravity(Vec3::zero());
        // The explosion: a persistent user force, applied directly
        // to the world, not through the sink.
        assert!(world.apply_force("hero", Vec3::new(20.0, 0.0, 0.0)));
        let dt = world.timestep;
        for _ in 0..60 {
            {
                let mut sink = PhysicsWorldSink::new(&mut world);
                sink.apply_force("hero", Vec3::new(10.0, 0.0, 0.0));
            }
            world.step(dt);
        }
        let v = world.velocity_of("hero").expect("hero velocity");
        assert!(
            (v.x - 15.0).abs() < 0.5,
            "explosion (20 N) + controller (10 N) on 2 kg for 1 s: v={v:?} (expected ~15 m/s)"
        );
    }

    #[test]
    fn car_live_sink_applies_acceleration_once_per_frame() {
        let mut hero = GameObject::model_3d("hero", "Hero", "");
        hero.kind = ObjectKind::Box3d;
        hero.asset = None;
        hero.scale = Vec3::new(1.0, 1.0, 1.0);
        hero.physics.enabled = true;
        hero.physics.mass_kg = 2.0;
        hero.physics.shape = Shape::Box;
        let scene = Scene {
            name: "Test".to_string(),
            objects: vec![hero],
            events: vec![],
            active_camera_id: None,
            background: [0.0, 0.0, 0.0],
            lighting_quality: Default::default(),
            frame_gen: Default::default(),
            respawn_point: None,
        };
        let mut world = PhysicsWorld::from_scene(&scene);
        world.set_gravity(Vec3::zero());
        let dt = world.timestep;
        let initial_velocity = world.velocity_of("hero").unwrap().x;
        let state = body_state_from_world_auto(&world, "hero", 0.0).unwrap();
        let output = step(
            ControllerKind::Car,
            ControllerKind::Car.default_params(),
            ControllerInput {
                accelerate: true,
                ..Default::default()
            },
            state,
            dt,
        );
        apply_output(&mut PhysicsWorldSink::new(&mut world), "hero", output);
        world.step(dt);
        let measured_velocity = world.velocity_of("hero").unwrap().x;
        let measured_acceleration = (measured_velocity - initial_velocity) / dt;
        let expected_velocity = output.velocity.x;
        let expected_acceleration = (expected_velocity - initial_velocity) / dt;
        assert!(
            (measured_velocity - expected_velocity).abs() < 0.02,
            "live velocity should match the controller's acceleration, got {measured_velocity}, expected {expected_velocity}"
        );
        assert!(
            (measured_acceleration - expected_acceleration).abs() < 1.0,
            "one-frame acceleration must not be doubled: got {measured_acceleration}, expected {expected_acceleration}"
        );
    }

    #[test]
    fn apply_output_writes_velocity_and_force_to_a_sink() {
        let mut sink = InMemorySink::default();
        let params = ControllerKind::Car.default_params();
        let out = step(
            ControllerKind::Car,
            params,
            ControllerInput {
                accelerate: true,
                ..Default::default()
            },
            BodyState::at_rest(2.0),
            1.0 / 60.0,
        );
        apply_output(&mut sink, "obj-car", out);
        let v = sink.velocities["obj-car"];
        assert!(v.x > 0.0, "velocity applied, got {:?}", v);
        assert_eq!(
            sink.forces["obj-car"],
            Vec3::zero(),
            "velocity drives car acceleration"
        );
        // Platformer output writes zero to clear any previous force.
        let mut sink2 = InMemorySink::default();
        let pout = step(
            ControllerKind::Platformer,
            platformer_params(),
            ControllerInput {
                move_x: 1.0,
                ..Default::default()
            },
            BodyState::at_rest(1.0),
            1.0 / 60.0,
        );
        apply_output(&mut sink2, "obj-hero", pout);
        assert!(sink2.velocities.contains_key("obj-hero"));
        assert_eq!(sink2.forces["obj-hero"], Vec3::zero());
    }

    #[test]
    fn controller_dropdown_lists_four_presets() {
        let labels: Vec<&str> = ControllerKind::all().iter().map(|k| k.label()).collect();
        assert_eq!(
            labels,
            vec!["Platformer", "Top-down", "Twin-stick shooter", "Car"]
        );
    }
}

#[cfg(test)]
mod audit_regressions {
    use super::*;

    #[test]
    fn jump_edge_requires_full_value_threshold() {
        let map = InputMap::default();
        let events = [InputEvent {
            code: input::InputCode::Key("Space".into()),
            device_id: None,
            pressed: true,
            value: 0.5,
        }];
        let input = ControllerInput::from_input_events(&map, &events);
        assert!(!input.jump);
        assert!(input.jump_held);
    }
}
