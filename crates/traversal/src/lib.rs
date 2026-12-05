//! Vehicles, mounts and flying traversal (open-world item 57).
//!
//! Fast travel that happens in the world — ride or fly there — not a
//! menu. Headless state machine + pure functions only; no UI here.
//! The editor presents mount / vehicle / flying choices as dropdowns
//! (see README.md), and the `controllers` crate's ready-made presets
//! (round 3, item 21) are the input side of the same movement — the
//! seam is documented in README.md because that crate is still an
//! empty scaffold in this workspace at the time of writing.
//!
//! `ride_step` is pure kinematics. `ride_step_physics` routes the
//! same step through the physics world (ray casts only, never a
//! simulation step) for ground following and collision response,
//! and `ride_step_with_stamina` / `ride_step_physics_with_stamina`
//! add sprint stamina on top (see [`Stamina`]).
//!
//! Speeds are in metres per second, turn rates in degrees per second.
//! On foot the player moves at 4 m/s.

use engine_core::Vec3;
use physics::PhysicsWorld;
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum TraversalError {
    #[error("cannot mount {0:?}: already mounted/flying (state: {1:?})")]
    AlreadyMounted(TraversalKind, RiderState),
    #[error("cannot dismount: already on foot")]
    AlreadyOnFoot,
    #[error("cannot take off: must be mounted on a flying kind first (state: {0:?})")]
    NotMountedFlying(RiderState),
    #[error("cannot land: not flying (state: {0:?})")]
    NotFlying(RiderState),
    #[error("cannot dismount while flying; land first (state: {0:?})")]
    CannotDismountFlying(RiderState),
    #[error("cannot mount a flying kind directly into the air: mount first, then take off")]
    MountFlyingDirectly,
}

/// Speed on foot, m/s.
pub const ON_FOOT_SPEED_MPS: f32 = 4.0;
/// On-foot turn rate, deg/s.
pub const ON_FOOT_TURN_DEG_S: f32 = 180.0;

/// Ground mounts — dropdown enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MountKind {
    Horse,
    Wolf,
    Stag,
}

impl MountKind {
    pub fn options() -> &'static [(&'static str, &'static str)] {
        &[("horse", "Horse"), ("wolf", "Wolf"), ("stag", "Stag")]
    }
    pub fn speed_mps(&self) -> f32 {
        match self {
            MountKind::Horse => 9.0,
            MountKind::Wolf => 11.0,
            MountKind::Stag => 8.0,
        }
    }
    pub fn turn_rate_deg_s(&self) -> f32 {
        match self {
            MountKind::Horse => 120.0,
            MountKind::Wolf => 150.0,
            MountKind::Stag => 110.0,
        }
    }
}

/// Vehicles — dropdown enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VehicleKind {
    Cart,
    Car,
    Boat,
}

impl VehicleKind {
    pub fn options() -> &'static [(&'static str, &'static str)] {
        &[("cart", "Cart"), ("car", "Car"), ("boat", "Boat")]
    }
    pub fn speed_mps(&self) -> f32 {
        match self {
            VehicleKind::Cart => 6.0,
            VehicleKind::Car => 25.0,
            VehicleKind::Boat => 7.0,
        }
    }
    pub fn turn_rate_deg_s(&self) -> f32 {
        match self {
            VehicleKind::Cart => 70.0,
            VehicleKind::Car => 90.0,
            VehicleKind::Boat => 45.0,
        }
    }
}

/// Flying mounts / craft — dropdown enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlyKind {
    Griffin,
    Dragon,
    Glider,
}

impl FlyKind {
    pub fn options() -> &'static [(&'static str, &'static str)] {
        &[
            ("griffin", "Griffin"),
            ("dragon", "Dragon"),
            ("glider", "Glider"),
        ]
    }
    pub fn speed_mps(&self) -> f32 {
        match self {
            FlyKind::Griffin => 18.0,
            FlyKind::Dragon => 30.0,
            FlyKind::Glider => 12.0,
        }
    }
    pub fn turn_rate_deg_s(&self) -> f32 {
        match self {
            FlyKind::Griffin => 100.0,
            FlyKind::Dragon => 80.0,
            FlyKind::Glider => 60.0,
        }
    }
    /// Climb / descent rate, m/s.
    pub fn climb_rate_mps(&self) -> f32 {
        match self {
            FlyKind::Griffin => 5.0,
            FlyKind::Dragon => 8.0,
            FlyKind::Glider => 2.0,
        }
    }
}

/// Anything the player can ride — dropdown enum (kind + sub-kind).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TraversalKind {
    Mount(MountKind),
    Vehicle(VehicleKind),
    Flying(FlyKind),
}

impl TraversalKind {
    pub fn speed_mps(&self) -> f32 {
        match self {
            TraversalKind::Mount(m) => m.speed_mps(),
            TraversalKind::Vehicle(v) => v.speed_mps(),
            TraversalKind::Flying(f) => f.speed_mps(),
        }
    }

    pub fn turn_rate_deg_s(&self) -> f32 {
        match self {
            TraversalKind::Mount(m) => m.turn_rate_deg_s(),
            TraversalKind::Vehicle(v) => v.turn_rate_deg_s(),
            TraversalKind::Flying(f) => f.turn_rate_deg_s(),
        }
    }

    pub fn is_flying_kind(&self) -> bool {
        matches!(self, TraversalKind::Flying(_))
    }

    /// Name of the ready-made character-controller preset (round 3,
    /// item 21, `controllers` crate) this kind of traversal drives.
    /// The controllers crate is an empty scaffold at the time of
    /// writing, so this is the contract the shell wires up when it
    /// lands: "horse" / "car" / ... map to that crate's presets.
    pub fn controller_preset_name(&self) -> &'static str {
        match self {
            TraversalKind::Mount(MountKind::Horse) => "horse",
            TraversalKind::Mount(MountKind::Wolf) => "wolf",
            TraversalKind::Mount(MountKind::Stag) => "stag",
            TraversalKind::Vehicle(VehicleKind::Cart) => "cart",
            TraversalKind::Vehicle(VehicleKind::Car) => "car",
            TraversalKind::Vehicle(VehicleKind::Boat) => "boat",
            TraversalKind::Flying(FlyKind::Griffin) => "griffin",
            TraversalKind::Flying(FlyKind::Dragon) => "dragon",
            TraversalKind::Flying(FlyKind::Glider) => "glider",
        }
    }
}

/// Rider state machine: OnFoot <-> Mounted <-> Flying.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RiderState {
    OnFoot,
    Mounted { kind: TraversalKind },
    Flying { kind: FlyKind, altitude_m: f32 },
}

impl Default for RiderState {
    fn default() -> Self {
        RiderState::OnFoot
    }
}

impl RiderState {
    /// Mount a mount/vehicle, or a flying kind (on the ground — it
    /// still needs `take_off` to fly). Errors if already mounted or
    /// flying.
    pub fn mount(&self, kind: TraversalKind) -> Result<RiderState, TraversalError> {
        match self {
            RiderState::OnFoot => Ok(RiderState::Mounted { kind }),
            other => Err(TraversalError::AlreadyMounted(kind, *other)),
        }
    }

    /// Dismount: returns control on foot. Errors if already on foot
    /// (flying must `land` first).
    pub fn dismount(&self) -> Result<RiderState, TraversalError> {
        match self {
            RiderState::Mounted { .. } => Ok(RiderState::OnFoot),
            RiderState::Flying { .. } => Err(TraversalError::CannotDismountFlying(*self)),
            RiderState::OnFoot => Err(TraversalError::AlreadyOnFoot),
        }
    }

    /// Take off: only from Mounted on a flying kind. Starts at the
    /// ground (altitude 0).
    pub fn take_off(&self) -> Result<RiderState, TraversalError> {
        match self {
            RiderState::Mounted {
                kind: TraversalKind::Flying(fly),
            } => Ok(RiderState::Flying {
                kind: *fly,
                altitude_m: 0.0,
            }),
            other => Err(TraversalError::NotMountedFlying(*other)),
        }
    }

    /// Land: flying -> mounted on the same flying kind, on the ground.
    pub fn land(&self) -> Result<RiderState, TraversalError> {
        match self {
            RiderState::Flying { kind, .. } => Ok(RiderState::Mounted {
                kind: TraversalKind::Flying(*kind),
            }),
            other => Err(TraversalError::NotFlying(*other)),
        }
    }

    /// Effective movement speed for the current state.
    pub fn effective_speed_mps(&self) -> f32 {
        match self {
            RiderState::OnFoot => ON_FOOT_SPEED_MPS,
            RiderState::Mounted { kind } => kind.speed_mps(),
            RiderState::Flying { kind, .. } => kind.speed_mps(),
        }
    }

    /// Effective turn rate for the current state.
    pub fn effective_turn_rate_deg_s(&self) -> f32 {
        match self {
            RiderState::OnFoot => ON_FOOT_TURN_DEG_S,
            RiderState::Mounted { kind } => kind.turn_rate_deg_s(),
            RiderState::Flying { kind, .. } => kind.turn_rate_deg_s(),
        }
    }

    pub fn is_flying(&self) -> bool {
        matches!(self, RiderState::Flying { .. })
    }
}

/// Flight configuration (editor dropdowns / number fields).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FlightConfig {
    /// Hard ceiling: altitude never exceeds this (clamped).
    pub ceiling_m: f32,
    /// Maximum bank angle in a turn, degrees.
    pub max_bank_deg: f32,
}

impl Default for FlightConfig {
    fn default() -> Self {
        Self {
            ceiling_m: 120.0,
            max_bank_deg: 45.0,
        }
    }
}

/// Pure function: clamp an altitude to [0, ceiling].
pub fn clamp_altitude(altitude_m: f32, ceiling_m: f32) -> f32 {
    altitude_m.clamp(0.0, ceiling_m.max(0.0))
}

/// Pure function: bank angle for a turn. Bank grows with turn rate
/// and speed (bank_deg = turn_rate_deg_s * speed_mps * 0.05) and is
/// clamped to +/- `max_bank_deg`. `turn_input` is -1..=1 (left..right).
pub fn bank_angle_deg(
    turn_rate_deg_s: f32,
    speed_mps: f32,
    turn_input: f32,
    max_bank_deg: f32,
) -> f32 {
    let bank = turn_rate_deg_s * speed_mps * 0.05 * turn_input.clamp(-1.0, 1.0);
    bank.clamp(-max_bank_deg.abs(), max_bank_deg.abs())
}

/// A 3D position + heading, for the headless ride function.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Pose {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    /// Heading in degrees; forward = (sin yaw, 0, cos yaw).
    pub yaw_deg: f32,
}

impl Pose {
    pub fn new(x: f32, y: f32, z: f32, yaw_deg: f32) -> Self {
        Self { x, y, z, yaw_deg }
    }
}

/// Headless ride step: advance `pose` by `dt` seconds under the
/// current rider state. `forward_input` -1..=1 (back..forward),
/// `turn_input` -1..=1 (left..right), `climb_input` -1..=1
/// (descend..climb; only meaningful while flying). Movement is driven
/// by the mount's speed / turn rate; on foot it is the on-foot values.
/// Flying altitude is clamped to the configured ceiling (and to the
/// ground, 0). Returns the new pose (and, for flying, the new altitude
/// is carried in the returned state).
///
/// This is pure kinematics: `pose.y` never changes for ground
/// movement (no ground following) and nothing blocks the rider. For
/// the physics-routed version, see [`ride_step_physics`].
pub fn ride_step(
    state: &RiderState,
    pose: &Pose,
    dt_secs: f32,
    forward_input: f32,
    turn_input: f32,
    climb_input: f32,
    flight: &FlightConfig,
) -> (Pose, RiderState) {
    ride_step_inner(state, pose, dt_secs, forward_input, turn_input, climb_input, flight, 1.0, None, None)
}

/// Maximum ground rise (m) the rider steps up onto in one frame
/// without being blocked (a kerb / low step / gentle ramp). A higher
/// rise is a wall: the collision ray below stops the rider.
pub const MAX_STEP_UP_M: f32 = 0.5;
/// Rider body radius (m) used for the collision ray: the step is
/// clamped so the rider stops this far short of an obstruction.
pub const RIDER_RADIUS_M: f32 = 0.5;
/// Sprint speed multiplier (see [`ride_step_with_stamina`]).
pub const SPRINT_MULTIPLIER: f32 = 1.5;
/// Stamina fraction at which exhaustion clears (see [`Stamina`]).
pub const EXHAUSTED_RECOVERY_FRACTION: f32 = 0.25;

/// Physics-routed ride step: the same kinematics as [`ride_step`],
/// then ground following + collision response against the physics
/// world, for ground mounts/vehicles and on-foot movement. Flying
/// is untouched (no ground, no collision — the sky is empty).
///
/// * Ground follow: after the kinematic step, the ground height under
///   the new position is read from above (`ground_height_at`); the
///   rider's y snaps to it when the rise is at most
///   [`MAX_STEP_UP_M`] (kerbs, ramps, walking downhill), and stays
///   when the rise is higher (a wall — the collision below should
///   already have stopped the horizontal move). With no ground below
///   (a pit, or no 3D colliders at all) y is left alone: this step
///   follows ground, it does not simulate falling.
/// * Collision: a horizontal ray at chest height (`pose.y + 0.5`)
///   along the move direction, up to the step length plus
///   [`RIDER_RADIUS_M`]. A hit clamps the step to
///   (hit distance − radius), then the remaining movement slides
///   along the hit surface (projected onto the plane perpendicular
///   to the hit normal) with a second ray check; if the slide is
///   blocked too, the rider stops.
///
/// `rider_id` names the rider's own physics body, if it has one, so
/// its collider never blocks its own rays; `None` when the rider is
/// a pure pose. The world is only read (ray casts), never stepped —
/// but the rays need at least one physics `step()` since the world
/// was built or bodies were added/removed (the broad-phase BVH is
/// built by the step), so call this after the world's first step.
pub fn ride_step_physics(
    state: &RiderState,
    pose: &Pose,
    dt_secs: f32,
    forward_input: f32,
    turn_input: f32,
    climb_input: f32,
    flight: &FlightConfig,
    physics: &PhysicsWorld,
    rider_id: Option<&str>,
) -> (Pose, RiderState) {
    ride_step_inner(
        state,
        pose,
        dt_secs,
        forward_input,
        turn_input,
        climb_input,
        flight,
        1.0,
        Some(physics),
        rider_id,
    )
}

/// Stamina: a drain/regen scalar for sprinting and flying climbs.
/// It lives beside [`RiderState`], not in it — the enum's variants
/// are matched by value in existing code, so the enum stays
/// unchanged and stamina is carried by the caller (one per rider).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Stamina {
    /// Current stamina, 0..=`max`.
    pub value: f32,
    /// Full stamina.
    pub max: f32,
    /// Drain while sprinting, per second.
    pub drain_per_sec: f32,
    /// Regen while not sprinting, per second (doubled at rest).
    pub regen_per_sec: f32,
    /// Latched at 0 stamina; clears only at
    /// [`EXHAUSTED_RECOVERY_FRACTION`] of max (see [`tick`](Self::tick)).
    pub exhausted: bool,
}

impl Default for Stamina {
    fn default() -> Self {
        Self {
            value: 100.0,
            max: 100.0,
            drain_per_sec: 10.0,
            regen_per_sec: 15.0,
            exhausted: false,
        }
    }
}

impl Stamina {
    pub fn new(max: f32, drain_per_sec: f32, regen_per_sec: f32) -> Self {
        let max = max.max(0.0);
        Self {
            value: max,
            max,
            drain_per_sec: drain_per_sec.max(0.0),
            regen_per_sec: regen_per_sec.max(0.0),
            exhausted: false,
        }
    }

    /// Whether the rider may sprint right now (not exhausted).
    pub fn can_sprint(&self) -> bool {
        !self.exhausted
    }

    /// Advance stamina by `dt` seconds. Drains while sprinting
    /// (50% faster while climbing in flight); regens while not
    /// sprinting (twice as fast at rest — no movement input at all).
    /// Exhaustion latches at 0 and clears only once stamina has
    /// recovered to [`EXHAUSTED_RECOVERY_FRACTION`] of max, so a
    /// spent rider cannot sprint again the instant a point returns.
    pub fn tick(&mut self, dt_secs: f32, sprinting: bool, climbing: bool, resting: bool) {
        let dt = dt_secs.max(0.0);
        if sprinting {
            let drain = self.drain_per_sec * if climbing { 1.5 } else { 1.0 };
            self.value = (self.value - drain * dt).max(0.0);
            if self.value <= 0.0 {
                self.exhausted = true;
            }
        } else {
            let regen = self.regen_per_sec * if resting { 2.0 } else { 1.0 };
            self.value = (self.value + regen * dt).min(self.max);
            if self.exhausted && self.value >= EXHAUSTED_RECOVERY_FRACTION * self.max {
                self.exhausted = false;
            }
        }
    }
}

/// Ride step with stamina: like [`ride_step`], but `sprint` (when
/// the rider is actually moving and not exhausted) multiplies
/// horizontal speed by [`SPRINT_MULTIPLIER`] and drains
/// [`Stamina`] — faster while climbing in flight. Not sprinting
/// regens it (faster at rest). While exhausted, sprint does nothing
/// until stamina recovers to [`EXHAUSTED_RECOVERY_FRACTION`] of max —
/// and an exhausted sprint attempt holds stamina at 0 instead of
/// regening, so the rider must stop asking for sprint (walk or rest)
/// before it recovers.
/// Flying altitude / climb rate are not multiplied — sprint is
/// horizontal speed only.
pub fn ride_step_with_stamina(
    state: &RiderState,
    pose: &Pose,
    dt_secs: f32,
    forward_input: f32,
    turn_input: f32,
    climb_input: f32,
    flight: &FlightConfig,
    sprint: bool,
    stamina: &mut Stamina,
) -> (Pose, RiderState) {
    ride_step_physics_with_stamina(
        state, pose, dt_secs, forward_input, turn_input, climb_input, flight, sprint, stamina, None, None,
    )
}

/// The full ride step: physics routing ([`ride_step_physics`]) plus
/// stamina ([`ride_step_with_stamina`]) in one call. Pass `None` for
/// `physics` to get the pure-kinematics + stamina version.
#[allow(clippy::too_many_arguments)]
pub fn ride_step_physics_with_stamina(
    state: &RiderState,
    pose: &Pose,
    dt_secs: f32,
    forward_input: f32,
    turn_input: f32,
    climb_input: f32,
    flight: &FlightConfig,
    sprint: bool,
    stamina: &mut Stamina,
    physics: Option<&PhysicsWorld>,
    rider_id: Option<&str>,
) -> (Pose, RiderState) {
    let moving = forward_input.abs() > f32::EPSILON;
    let sprint_attempt = sprint && moving;
    let sprinting = sprint_attempt && stamina.can_sprint();
    let climbing = state.is_flying() && climb_input > 0.0;
    let resting = !moving && climb_input.abs() <= f32::EPSILON;
    let multiplier = if sprinting { SPRINT_MULTIPLIER } else { 1.0 };
    let (next, next_state) = ride_step_inner(
        state,
        pose,
        dt_secs,
        forward_input,
        turn_input,
        climb_input,
        flight,
        multiplier,
        physics,
        rider_id,
    );
    // An exhausted sprint attempt neither drains nor regens: the
    // rider is still asking for sprint, so stamina stays latched at
    // 0 instead of the non-sprinting branch regening it in the same
    // step. Only walking (sprint off) or resting recovers it.
    if !(sprint_attempt && stamina.exhausted) {
        stamina.tick(dt_secs, sprinting, climbing, resting);
    }
    (next, next_state)
}

/// Shared core of every ride step: kinematics at `speed_multiplier`,
/// then optional physics routing (ground follow + collision) for
/// non-flying states.
#[allow(clippy::too_many_arguments)]
fn ride_step_inner(
    state: &RiderState,
    pose: &Pose,
    dt_secs: f32,
    forward_input: f32,
    turn_input: f32,
    climb_input: f32,
    flight: &FlightConfig,
    speed_multiplier: f32,
    physics: Option<&PhysicsWorld>,
    rider_id: Option<&str>,
) -> (Pose, RiderState) {
    let dt = dt_secs.max(0.0);
    let yaw = pose.yaw_deg + state.effective_turn_rate_deg_s() * turn_input.clamp(-1.0, 1.0) * dt;
    let speed = state.effective_speed_mps()
        * forward_input.clamp(-1.0, 1.0)
        * speed_multiplier.max(0.0);
    let r = yaw.to_radians();
    let mut next = Pose::new(
        pose.x + r.sin() * speed * dt,
        pose.y,
        pose.z + r.cos() * speed * dt,
        yaw,
    );
    let mut next_state = *state;
    if let RiderState::Flying { kind, altitude_m } = state {
        let alt = clamp_altitude(
            altitude_m + kind.climb_rate_mps() * climb_input.clamp(-1.0, 1.0) * dt,
            flight.ceiling_m,
        );
        next.y = alt;
        next_state = RiderState::Flying {
            kind: *kind,
            altitude_m: alt,
        };
    }
    if let Some(world) = physics {
        if !state.is_flying() {
            next = apply_physics_to_step(world, pose, next, rider_id);
        }
    }
    (next, next_state)
}

/// Ground follow + collision for one kinematic step (see
/// [`ride_step_physics`]).
fn apply_physics_to_step(
    world: &PhysicsWorld,
    pose: &Pose,
    next: Pose,
    rider_id: Option<&str>,
) -> Pose {
    let mut out = next;
    let dx = next.x - pose.x;
    let dz = next.z - pose.z;
    let step_len = (dx * dx + dz * dz).sqrt();
    if step_len > 1e-6 {
        // Collision: chest-height ray along the move direction.
        let dir = Vec3::new(dx / step_len, 0.0, dz / step_len);
        let origin = Vec3::new(pose.x, pose.y + 0.5, pose.z);
        if let Some(hit) =
            world.cast_ray_3d(origin, dir, step_len + RIDER_RADIUS_M, rider_id)
        {
            let allowed = (hit.distance - RIDER_RADIUS_M).max(0.0);
            let scale = (allowed / step_len).min(1.0);
            let cx = dx * scale;
            let cz = dz * scale;
            // Slide: remaining movement projected onto the plane
            // perpendicular to the hit normal (horizontal part).
            let rx = dx - cx;
            let rz = dz - cz;
            let dot = rx * hit.normal.x + rz * hit.normal.z;
            let mut sx = rx - hit.normal.x * dot;
            let mut sz = rz - hit.normal.z * dot;
            let slide_len = (sx * sx + sz * sz).sqrt();
            if slide_len > 1e-6 {
                // Second ray check along the slide; if blocked, stop.
                let sdir = Vec3::new(sx / slide_len, 0.0, sz / slide_len);
                let sorigin = Vec3::new(pose.x + cx, pose.y + 0.5, pose.z + cz);
                if let Some(hit2) =
                    world.cast_ray_3d(sorigin, sdir, slide_len + RIDER_RADIUS_M, rider_id)
                {
                    let allowed2 = (hit2.distance - RIDER_RADIUS_M).max(0.0);
                    let scale2 = (allowed2 / slide_len).min(1.0);
                    sx *= scale2;
                    sz *= scale2;
                }
                out.x = pose.x + cx + sx;
                out.z = pose.z + cz + sz;
            } else {
                out.x = pose.x + cx;
                out.z = pose.z + cz;
            }
        }
    }
    // Ground follow at the final (x, z): read the ground from above
    // the rider's current height and snap to it when the rise is
    // steppable. A higher rise is a wall the ray above should
    // already have stopped us at; leave y alone there.
    let from_y = pose.y.max(out.y) + 1.0;
    if let Some(ground) = world.ground_height_at(out.x, out.z, from_y, rider_id) {
        if ground <= pose.y + MAX_STEP_UP_M {
            out.y = ground;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mounting_changes_the_effective_speed() {
        let on_foot = RiderState::OnFoot;
        assert_eq!(on_foot.effective_speed_mps(), ON_FOOT_SPEED_MPS);
        let horse = on_foot
            .mount(TraversalKind::Mount(MountKind::Horse))
            .unwrap();
        assert_eq!(horse.effective_speed_mps(), 9.0);
        let car = RiderState::OnFoot
            .mount(TraversalKind::Vehicle(VehicleKind::Car))
            .unwrap();
        assert_eq!(car.effective_speed_mps(), 25.0);
        let dragon = RiderState::OnFoot
            .mount(TraversalKind::Flying(FlyKind::Dragon))
            .unwrap();
        assert_eq!(dragon.effective_speed_mps(), 30.0);
    }

    #[test]
    fn dismount_restores_on_foot_control() {
        let horse = RiderState::OnFoot
            .mount(TraversalKind::Mount(MountKind::Horse))
            .unwrap();
        let back = horse.dismount().unwrap();
        assert_eq!(back, RiderState::OnFoot);
        assert_eq!(back.effective_speed_mps(), ON_FOOT_SPEED_MPS);
        assert_eq!(back.effective_turn_rate_deg_s(), ON_FOOT_TURN_DEG_S);
    }

    #[test]
    fn state_machine_rejects_invalid_transitions() {
        let horse = RiderState::OnFoot
            .mount(TraversalKind::Mount(MountKind::Horse))
            .unwrap();
        // Mount while already mounted.
        assert!(matches!(
            horse.mount(TraversalKind::Mount(MountKind::Wolf)),
            Err(TraversalError::AlreadyMounted(_, _))
        ));
        // Take off on a ground mount.
        assert!(matches!(
            horse.take_off(),
            Err(TraversalError::NotMountedFlying(_))
        ));
        // Take off on foot.
        assert!(matches!(
            RiderState::OnFoot.take_off(),
            Err(TraversalError::NotMountedFlying(_))
        ));
        // Land while on foot / mounted.
        assert!(matches!(
            RiderState::OnFoot.land(),
            Err(TraversalError::NotFlying(_))
        ));
        assert!(matches!(horse.land(), Err(TraversalError::NotFlying(_))));
        // Dismount while on foot.
        assert!(matches!(
            RiderState::OnFoot.dismount(),
            Err(TraversalError::AlreadyOnFoot)
        ));
        // Dismount while flying: must land first.
        let flying = RiderState::OnFoot
            .mount(TraversalKind::Flying(FlyKind::Griffin))
            .unwrap()
            .take_off()
            .unwrap();
        assert!(flying.is_flying());
        assert!(matches!(
            flying.dismount(),
            Err(TraversalError::CannotDismountFlying(_))
        ));
        // Land, then dismount works.
        assert_eq!(
            flying.land().unwrap().dismount().unwrap(),
            RiderState::OnFoot
        );
    }

    #[test]
    fn flying_altitude_clamps_to_the_configured_ceiling() {
        assert_eq!(clamp_altitude(200.0, 120.0), 120.0);
        assert_eq!(clamp_altitude(-5.0, 120.0), 0.0);
        assert_eq!(clamp_altitude(60.0, 120.0), 60.0);
        // Through ride_step: climbing hard for a long time stops at
        // the ceiling, and descending stops at the ground.
        let flight = FlightConfig::default(); // ceiling 120 m
        let flying = RiderState::Flying {
            kind: FlyKind::Dragon,
            altitude_m: 115.0,
        };
        let pose = Pose::new(0.0, 115.0, 0.0, 0.0);
        let (up, state) = ride_step(&flying, &pose, 10.0, 0.0, 0.0, 1.0, &flight);
        assert_eq!(up.y, 120.0);
        assert_eq!(
            state,
            RiderState::Flying {
                kind: FlyKind::Dragon,
                altitude_m: 120.0
            }
        );
        let low = RiderState::Flying {
            kind: FlyKind::Dragon,
            altitude_m: 2.0,
        };
        let (down, _) = ride_step(
            &low,
            &Pose::new(0.0, 2.0, 0.0, 0.0),
            10.0,
            0.0,
            0.0,
            -1.0,
            &flight,
        );
        assert_eq!(down.y, 0.0);
        // A lower ceiling clamps lower.
        let low_ceiling = FlightConfig {
            ceiling_m: 30.0,
            max_bank_deg: 45.0,
        };
        assert_eq!(clamp_altitude(50.0, low_ceiling.ceiling_m), 30.0);
    }

    #[test]
    fn ride_step_is_driven_by_mount_params() {
        let flight = FlightConfig::default();
        // Horse at 9 m/s forward for 2 s, heading 0 (+z): z += 18.
        let horse = RiderState::OnFoot
            .mount(TraversalKind::Mount(MountKind::Horse))
            .unwrap();
        let (pose, _) = ride_step(
            &horse,
            &Pose::new(0.0, 0.0, 0.0, 0.0),
            2.0,
            1.0,
            0.0,
            0.0,
            &flight,
        );
        assert!((pose.z - 18.0).abs() < 1e-5, "z = {}", pose.z);
        // On foot the same input moves 8 m.
        let (walk, _) = ride_step(
            &RiderState::OnFoot,
            &Pose::new(0.0, 0.0, 0.0, 0.0),
            2.0,
            1.0,
            0.0,
            0.0,
            &flight,
        );
        assert!((walk.z - 8.0).abs() < 1e-5, "z = {}", walk.z);
        // Turning: horse turn rate 120 deg/s, full right for 1 s.
        let (turned, _) = ride_step(
            &horse,
            &Pose::new(0.0, 0.0, 0.0, 0.0),
            1.0,
            0.0,
            1.0,
            0.0,
            &flight,
        );
        assert!(
            (turned.yaw_deg - 120.0).abs() < 1e-5,
            "yaw = {}",
            turned.yaw_deg
        );
    }

    #[test]
    fn banking_is_a_pure_function_and_clamps() {
        // Griffin: 100 deg/s * 18 m/s * 0.05 = 90 deg raw, clamped to 45.
        assert_eq!(bank_angle_deg(100.0, 18.0, 1.0, 45.0), 45.0);
        assert_eq!(bank_angle_deg(100.0, 18.0, -1.0, 45.0), -45.0);
        // Gentle turn: 60 deg/s * 12 m/s * 0.05 * 0.5 = 18 deg.
        assert!((bank_angle_deg(60.0, 12.0, 0.5, 45.0) - 18.0).abs() < 1e-5);
        // No turn input -> no bank.
        assert_eq!(bank_angle_deg(100.0, 18.0, 0.0, 45.0), 0.0);
    }

    #[test]
    fn every_kind_has_a_controller_preset_name() {
        // The seam for the controllers crate (round 3, item 21):
        // each kind names the preset the shell wires up when it lands.
        assert_eq!(
            TraversalKind::Mount(MountKind::Horse).controller_preset_name(),
            "horse"
        );
        assert_eq!(
            TraversalKind::Vehicle(VehicleKind::Car).controller_preset_name(),
            "car"
        );
        assert_eq!(
            TraversalKind::Flying(FlyKind::Glider).controller_preset_name(),
            "glider"
        );
        assert!(TraversalKind::Flying(FlyKind::Dragon).is_flying_kind());
        assert!(!TraversalKind::Mount(MountKind::Horse).is_flying_kind());
    }

    #[test]
    fn serde_round_trip_for_rider_state() {
        let state = RiderState::Flying {
            kind: FlyKind::Griffin,
            altitude_m: 42.5,
        };
        let json = serde_json::to_string(&state).unwrap();
        assert_eq!(serde_json::from_str::<RiderState>(&json).unwrap(), state);
        let kind = TraversalKind::Vehicle(VehicleKind::Boat);
        let json = serde_json::to_string(&kind).unwrap();
        assert_eq!(serde_json::from_str::<TraversalKind>(&json).unwrap(), kind);
    }

    // --- Physics-routed steps + stamina ---

    use engine_core::{FrameGenMode, GameObject, ObjectKind, QualityMode, Scene, Shape};

    fn scene_with(objects: Vec<GameObject>) -> Scene {
        Scene {
            name: "Test".to_string(),
            objects,
            events: vec![],
            active_camera_id: None,
            background: [0.0, 0.0, 0.0],
            lighting_quality: QualityMode::Auto,
            frame_gen: FrameGenMode::Auto,
            respawn_point: None,
        }
    }

    fn ground() -> GameObject {
        let mut g = GameObject::model_3d("ground", "Ground", "");
        g.kind = ObjectKind::Box3d;
        g.asset = None;
        g.position = Vec3::new(0.0, -0.5, 0.0);
        g.scale = Vec3::new(20.0, 1.0, 20.0);
        g.physics.enabled = true;
        g.physics.is_static = true;
        g.physics.shape = Shape::Box;
        g
    }

    fn static_box(id: &str, position: Vec3, scale: Vec3) -> GameObject {
        let mut b = GameObject::model_3d(id, id, "");
        b.kind = ObjectKind::Box3d;
        b.asset = None;
        b.position = position;
        b.scale = scale;
        b.physics.enabled = true;
        b.physics.is_static = true;
        b.physics.shape = Shape::Box;
        b
    }

    /// Build a world and step it once: ray queries read the
    /// broad-phase BVH, which the pipeline step builds, so a fresh
    /// world answers no rays until its first step. The test worlds
    /// are static-only, so the step moves nothing.
    fn stepped_world(objects: Vec<GameObject>) -> PhysicsWorld {
        let mut world = PhysicsWorld::from_scene(&scene_with(objects));
        world.step(world.timestep);
        world
    }

    /// Walk forward in 1/60 s steps, returning the final pose.
    fn walk_physics(world: &PhysicsWorld, state: &RiderState, start: Pose, seconds: f32) -> Pose {
        let flight = FlightConfig::default();
        let mut pose = start;
        let steps = (seconds * 60.0).round() as usize;
        for _ in 0..steps {
            let (next, _) = ride_step_physics(
                state,
                &pose,
                1.0 / 60.0,
                1.0,
                0.0,
                0.0,
                &flight,
                world,
                None,
            );
            pose = next;
        }
        pose
    }

    #[test]
    fn physics_step_follows_flat_ground_and_steps_up_a_kerb() {
        // Flat ground: y stays 0 while walking 4 m.
        let world = stepped_world(vec![ground()]);
        let end = walk_physics(
            &world,
            &RiderState::OnFoot,
            Pose::new(0.0, 0.0, 0.0, 0.0),
            1.0,
        );
        assert!((end.z - 4.0).abs() < 0.01, "flat walk z={}", end.z);
        assert!((end.y - 0.0).abs() < 1e-5, "flat walk y={}", end.y);

        // A 0.3 m kerb across the path (top y=0.3, leading edge
        // z=4.5): the rider steps up onto it and keeps walking on
        // top. The kerb runs long (z 4.5..12.5) so the 2 s walk
        // ends on top of it — a short kerb would be walked past
        // and the rider would correctly step back down to y=0,
        // which is what the walk-back half of this test checks.
        let kerb = static_box("kerb", Vec3::new(0.0, 0.15, 8.5), Vec3::new(4.0, 0.3, 8.0));
        let world2 = stepped_world(vec![ground(), kerb]);
        let end2 = walk_physics(
            &world2,
            &RiderState::OnFoot,
            Pose::new(0.0, 0.0, 0.0, 0.0),
            2.0,
        );
        assert!((end2.z - 8.0).abs() < 0.01, "kerb walk z={}", end2.z);
        assert!(
            (end2.y - 0.3).abs() < 0.01,
            "rider stepped up onto the kerb: y={} (expected 0.3)",
            end2.y
        );
        // And walking back down off it returns to ground level.
        let back = walk_physics(
            &world2,
            &RiderState::OnFoot,
            Pose::new(0.0, 0.3, 8.0, 180.0),
            2.0,
        );
        assert!((back.z - 0.0).abs() < 0.01, "walk back z={}", back.z);
        assert!(
            (back.y - 0.0).abs() < 0.01,
            "rider stepped back down: y={} (expected 0)",
            back.y
        );
    }

    #[test]
    fn physics_step_stops_at_a_wall_and_slides_along_it() {
        // A 1 m wall across the path (face z=4.5): walking straight
        // into it stops one rider-radius short of the face.
        let wall = static_box("wall", Vec3::new(0.0, 0.5, 5.0), Vec3::new(10.0, 1.0, 1.0));
        let world = stepped_world(vec![ground(), wall]);
        let end = walk_physics(
            &world,
            &RiderState::OnFoot,
            Pose::new(0.0, 0.0, 0.0, 0.0),
            2.0,
        );
        assert!(
            end.z > 3.5 && end.z < 4.2,
            "rider stopped before the wall: z={} (expected ~4.0, never past 4.5)",
            end.z
        );
        assert!((end.x - 0.0).abs() < 0.01, "no sideways drift: x={}", end.x);

        // Walking diagonally into the same wall slides along it:
        // z stops at the wall, x keeps growing.
        let diagonal = walk_physics(
            &world,
            &RiderState::OnFoot,
            Pose::new(-4.0, 0.0, 0.0, 45.0),
            2.0,
        );
        assert!(
            diagonal.z > 3.5 && diagonal.z < 4.2,
            "diagonal walk stopped at the wall: z={}",
            diagonal.z
        );
        assert!(
            diagonal.x > 0.0,
            "diagonal walk slid along the wall: x={} (expected > 0)",
            diagonal.x
        );
    }

    #[test]
    fn physics_step_leaves_flying_alone() {
        // Flying over the same wall: no ground snap, no collision.
        let wall = static_box("wall", Vec3::new(0.0, 0.5, 5.0), Vec3::new(10.0, 1.0, 1.0));
        let world = stepped_world(vec![ground(), wall]);
        let flying = RiderState::Flying {
            kind: FlyKind::Dragon,
            altitude_m: 10.0,
        };
        let flight = FlightConfig::default();
        let (pose, _) = ride_step_physics(
            &flying,
            &Pose::new(0.0, 10.0, 0.0, 0.0),
            1.0,
            1.0,
            0.0,
            0.0,
            &flight,
            &world,
            None,
        );
        assert!((pose.z - 30.0).abs() < 0.01, "flying z={}", pose.z);
        assert!((pose.y - 10.0).abs() < 1e-5, "flying y={} (not snapped to ground)", pose.y);
    }

    #[test]
    fn stamina_drains_while_sprinting_and_regens_at_rest() {
        let flight = FlightConfig::default();
        let mut stamina = Stamina::default(); // 100, drain 10/s, regen 15/s
        // Sprint 1 s on foot: 4 m/s * 1.5 = 6 m, stamina 100 -> 90.
        let (pose, _) = ride_step_with_stamina(
            &RiderState::OnFoot,
            &Pose::new(0.0, 0.0, 0.0, 0.0),
            1.0,
            1.0,
            0.0,
            0.0,
            &flight,
            true,
            &mut stamina,
        );
        assert!((pose.z - 6.0).abs() < 1e-5, "sprint z={}", pose.z);
        assert!((stamina.value - 90.0).abs() < 1e-5, "stamina={}", stamina.value);
        // Rest 1 s (no input): regen 15 * 2 (rest bonus) = 30 -> capped at 100.
        let (_, _) = ride_step_with_stamina(
            &RiderState::OnFoot,
            &pose,
            1.0,
            0.0,
            0.0,
            0.0,
            &flight,
            false,
            &mut stamina,
        );
        assert!((stamina.value - 100.0).abs() < 1e-5, "rested stamina={}", stamina.value);
        // Walking (not sprinting, not resting) regens at the plain rate.
        stamina.value = 50.0;
        let (_, _) = ride_step_with_stamina(
            &RiderState::OnFoot,
            &pose,
            1.0,
            1.0,
            0.0,
            0.0,
            &flight,
            false,
            &mut stamina,
        );
        assert!((stamina.value - 65.0).abs() < 1e-5, "walking stamina={}", stamina.value);
    }

    #[test]
    fn exhausted_blocks_sprint_until_recovered() {
        let flight = FlightConfig::default();
        let mut stamina = Stamina {
            value: 5.0,
            ..Stamina::default()
        };
        // 1 s of sprinting drains the last 5 and latches exhaustion.
        let (p1, _) = ride_step_with_stamina(
            &RiderState::OnFoot,
            &Pose::new(0.0, 0.0, 0.0, 0.0),
            1.0,
            1.0,
            0.0,
            0.0,
            &flight,
            true,
            &mut stamina,
        );
        assert!((p1.z - 6.0).abs() < 1e-5, "last sprint z={}", p1.z);
        assert_eq!(stamina.value, 0.0);
        assert!(stamina.exhausted);
        // Exhausted: sprint does nothing (plain 4 m/s), and does not
        // drain further.
        let (p2, _) = ride_step_with_stamina(
            &RiderState::OnFoot,
            &p1,
            1.0,
            1.0,
            0.0,
            0.0,
            &flight,
            true,
            &mut stamina,
        );
        assert!((p2.z - p1.z - 4.0).abs() < 1e-5, "exhausted z step={}", p2.z - p1.z);
        assert_eq!(stamina.value, 0.0);
        // Resting 1 s regens 30 -> 30 >= 25% of 100: exhaustion clears.
        let (_, _) = ride_step_with_stamina(
            &RiderState::OnFoot,
            &p2,
            1.0,
            0.0,
            0.0,
            0.0,
            &flight,
            false,
            &mut stamina,
        );
        assert!((stamina.value - 30.0).abs() < 1e-5, "recovered stamina={}", stamina.value);
        assert!(!stamina.exhausted, "exhaustion cleared at 25%+");
        // Sprint works again.
        let (p3, _) = ride_step_with_stamina(
            &RiderState::OnFoot,
            &p2,
            1.0,
            1.0,
            0.0,
            0.0,
            &flight,
            true,
            &mut stamina,
        );
        assert!((p3.z - p2.z - 6.0).abs() < 1e-5, "sprint again z step={}", p3.z - p2.z);
    }

    #[test]
    fn stamina_drains_faster_while_climbing_in_flight() {
        let flight = FlightConfig::default();
        let mut stamina = Stamina::default();
        let flying = RiderState::Flying {
            kind: FlyKind::Dragon,
            altitude_m: 10.0,
        };
        // Sprint + climb 1 s: drain 10 * 1.5 = 15.
        let (_, _) = ride_step_with_stamina(
            &flying,
            &Pose::new(0.0, 10.0, 0.0, 0.0),
            1.0,
            1.0,
            0.0,
            1.0,
            &flight,
            true,
            &mut stamina,
        );
        assert!((stamina.value - 85.0).abs() < 1e-5, "climb-sprint stamina={}", stamina.value);
    }
}
