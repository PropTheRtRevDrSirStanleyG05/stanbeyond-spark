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
//! Speeds are in metres per second, turn rates in degrees per second.
//! On foot the player moves at 4 m/s.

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
pub fn ride_step(
    state: &RiderState,
    pose: &Pose,
    dt_secs: f32,
    forward_input: f32,
    turn_input: f32,
    climb_input: f32,
    flight: &FlightConfig,
) -> (Pose, RiderState) {
    let dt = dt_secs.max(0.0);
    let yaw = pose.yaw_deg + state.effective_turn_rate_deg_s() * turn_input.clamp(-1.0, 1.0) * dt;
    let speed = state.effective_speed_mps() * forward_input.clamp(-1.0, 1.0);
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
    (next, next_state)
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
}
