//! Destructible props — fracture on impact.
//!
//! A prop carries a [`FracturePlan`]: how many pieces it breaks into,
//! the impact-force threshold below which it stays whole, and the speed
//! range pieces fly off at. [`fracture`] is headless: given an impact
//! force, an impact point and an impact direction, it either returns
//! [`FractureResult::Intact`] (soft tap) or a list of spawned
//! [`Piece`]s. Each piece is a sub-box of the prop's bounds — its shape
//! data is the convex hull of that sub-box (an axis-aligned box has 8
//! hull vertices, listed in [`Piece::hull_vertices`]) — with a velocity
//! pointing away from the impact point, a mass fraction, and a spin.
//! The physics worker later turns pieces into real Rapier bodies (see
//! the seam in README.md); this crate never touches the physics engine.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum DestructibleError {
    #[error("fracture plan invalid: {0}")]
    InvalidPlan(String),
    #[error("fracture input invalid: {0}")]
    InvalidInput(String),
    #[error("serde error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// How a prop breaks. All values are editor dropdown/slider values.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FracturePlan {
    /// Number of pieces a full fracture spawns (2–64).
    pub piece_count: u32,
    /// Minimum impact force that fractures the prop. Below this, the
    /// prop stays whole. Same force units as the physics impact events.
    pub fracture_threshold: f32,
    /// Piece launch speed at exactly the threshold force.
    pub min_piece_speed: f32,
    /// Piece launch speed at very hard impacts (force >= 3× threshold).
    /// Speed scales linearly between the two between threshold and 3×.
    pub max_piece_speed: f32,
    /// Maximum spin (radians / second) given to a piece.
    pub max_spin: f32,
}

impl Default for FracturePlan {
    fn default() -> Self {
        FracturePlan {
            piece_count: 8,
            fracture_threshold: 10.0,
            min_piece_speed: 2.0,
            max_piece_speed: 8.0,
            max_spin: 6.0,
        }
    }
}

impl FracturePlan {
    pub fn validate(&self) -> Result<(), DestructibleError> {
        if self.piece_count < 2 || self.piece_count > 64 {
            return Err(DestructibleError::InvalidPlan(format!(
                "piece_count must be 2..=64, got {}",
                self.piece_count
            )));
        }
        if self.fracture_threshold <= 0.0 || !self.fracture_threshold.is_finite() {
            return Err(DestructibleError::InvalidPlan(format!(
                "fracture_threshold must be > 0, got {}",
                self.fracture_threshold
            )));
        }
        if !self.min_piece_speed.is_finite()
            || !self.max_piece_speed.is_finite()
            || self.min_piece_speed < 0.0
            || self.max_piece_speed < self.min_piece_speed
        {
            return Err(DestructibleError::InvalidPlan(format!(
                "need 0 <= min_piece_speed <= max_piece_speed, got {} / {}",
                self.min_piece_speed, self.max_piece_speed
            )));
        }
        if !self.max_spin.is_finite() || self.max_spin < 0.0 {
            return Err(DestructibleError::InvalidPlan(format!(
                "max_spin must be >= 0, got {}",
                self.max_spin
            )));
        }
        Ok(())
    }
}

/// A breakable prop: an axis-aligned box in the world.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Prop {
    pub name: String,
    /// Box centre in world units.
    pub center: [f32; 3],
    /// Box half-extents in world units.
    pub half_extents: [f32; 3],
    pub plan: FracturePlan,
}

/// One spawned piece: a sub-box of the prop, with launch data.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Piece {
    pub id: u32,
    /// Piece centre in world units.
    pub center: [f32; 3],
    /// Piece half-extents (sub-box of the prop's bounds).
    pub half_extents: [f32; 3],
    /// Launch velocity, world units / second.
    pub velocity: [f32; 3],
    /// Spin around each axis, radians / second.
    pub angular_velocity: [f32; 3],
    /// Fraction of the prop's mass this piece carries; sums to 1.0.
    pub mass_fraction: f32,
}

impl Piece {
    /// Convex-hull vertices of this piece's box (8 corners, world space).
    /// The physics worker feeds these to Rapier as a convex hull.
    pub fn hull_vertices(&self) -> [[f32; 3]; 8] {
        let mut out = [[0.0; 3]; 8];
        let mut i = 0;
        for sx in [-1.0f32, 1.0] {
            for sy in [-1.0f32, 1.0] {
                for sz in [-1.0f32, 1.0] {
                    out[i] = [
                        self.center[0] + sx * self.half_extents[0],
                        self.center[1] + sy * self.half_extents[1],
                        self.center[2] + sz * self.half_extents[2],
                    ];
                    i += 1;
                }
            }
        }
        out
    }
}

/// Outcome of an impact.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FractureResult {
    /// Below threshold: the prop stays whole, no pieces spawn.
    Intact { impact_force: f32 },
    /// Fractured: the prop is replaced by these pieces.
    Fractured { pieces: Vec<Piece> },
}

/// Split `count` into a near-cubic grid whose dimensions multiply to
/// exactly `count`, preferring the currently longest cell axis.
fn grid_dims(count: u32, half: [f32; 3]) -> (u32, u32, u32) {
    let mut dims = [1u32, 1, 1];
    let mut order = [0usize, 1, 2];
    order.sort_by(|&a, &b| half[b].partial_cmp(&half[a]).unwrap());
    let mut remaining = count;
    let mut factor = 2u32;
    while remaining > 1 {
        if remaining % factor != 0 {
            factor += 1;
            continue;
        }
        remaining /= factor;
        // Grow the axis whose cells are currently longest.
        let mut best = order[0];
        let mut best_len = 0.0f32;
        for &ax in &order {
            let cell = 2.0 * half[ax] / dims[ax] as f32;
            if cell > best_len {
                best_len = cell;
                best = ax;
            }
        }
        dims[best] *= factor;
    }
    (dims[0], dims[1], dims[2])
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn len(a: [f32; 3]) -> f32 {
    (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt()
}

fn normalize(a: [f32; 3]) -> [f32; 3] {
    let scale = a[0].abs().max(a[1].abs()).max(a[2].abs());
    if scale == 0.0 {
        return [0.0; 3];
    }
    let scaled = [a[0] / scale, a[1] / scale, a[2] / scale];
    let scaled_len = (scaled[0] * scaled[0] + scaled[1] * scaled[1] + scaled[2] * scaled[2]).sqrt();
    [
        scaled[0] / scaled_len,
        scaled[1] / scaled_len,
        scaled[2] / scaled_len,
    ]
}

/// Deterministic per-piece jitter in [-1, 1] from a small hash — no RNG,
/// so the same impact always spawns the same pieces.
fn jitter(piece_id: u32, axis: u32) -> f32 {
    let mut h = piece_id
        .wrapping_mul(2654435761)
        .wrapping_add(axis.wrapping_mul(40503));
    h ^= h >> 13;
    h = h.wrapping_mul(1274126177);
    h ^= h >> 16;
    ((h % 2000) as f32 / 1000.0) - 1.0
}

/// Headless fracture. `impact_force` is in the same units as
/// [`FracturePlan::fracture_threshold`]; `impact_point` is where the
/// hit landed (world space); `impact_direction` is the direction the
/// hitting object was travelling (need not be normalised).
pub fn fracture(
    prop: &Prop,
    impact_force: f32,
    impact_point: [f32; 3],
    impact_direction: [f32; 3],
) -> Result<FractureResult, DestructibleError> {
    prop.plan.validate()?;
    if prop
        .half_extents
        .iter()
        .any(|extent| !extent.is_finite() || *extent < 0.0)
    {
        return Err(DestructibleError::InvalidInput(
            "half_extents must be finite and non-negative".into(),
        ));
    }
    if prop.center.iter().any(|component| !component.is_finite()) {
        return Err(DestructibleError::InvalidInput(
            "center must be finite".into(),
        ));
    }
    if !impact_force.is_finite()
        || impact_point.iter().any(|component| !component.is_finite())
        || impact_direction
            .iter()
            .any(|component| !component.is_finite())
    {
        return Err(DestructibleError::InvalidInput(
            "impact force, point, and direction must be finite".into(),
        ));
    }
    if impact_force < prop.plan.fracture_threshold {
        return Ok(FractureResult::Intact { impact_force });
    }
    // Launch speed scales linearly from min at threshold to max at 3x.
    let over = ((impact_force / prop.plan.fracture_threshold) - 1.0) / 2.0;
    let speed = prop.plan.min_piece_speed
        + (prop.plan.max_piece_speed - prop.plan.min_piece_speed) * over.clamp(0.0, 1.0);

    let (nx, ny, nz) = grid_dims(prop.plan.piece_count, prop.half_extents);
    let total_cells = nx * ny * nz;
    let count = prop.plan.piece_count as usize;
    let mut pieces = Vec::with_capacity(count);
    let mut id = 0u32;
    for ix in 0..nx {
        for iy in 0..ny {
            for iz in 0..nz {
                let center = [
                    prop.center[0] - prop.half_extents[0]
                        + (ix as f32 + 0.5) * (2.0 * prop.half_extents[0] / nx as f32),
                    prop.center[1] - prop.half_extents[1]
                        + (iy as f32 + 0.5) * (2.0 * prop.half_extents[1] / ny as f32),
                    prop.center[2] - prop.half_extents[2]
                        + (iz as f32 + 0.5) * (2.0 * prop.half_extents[2] / nz as f32),
                ];
                let half = [
                    prop.half_extents[0] / nx as f32,
                    prop.half_extents[1] / ny as f32,
                    prop.half_extents[2] / nz as f32,
                ];
                // Direction away from the impact point; if the impact
                // point is exactly at this piece's centre, fall back to
                // the impact direction.
                let mut away = sub(center, impact_point);
                if len(away) < 1e-4 {
                    away = impact_direction;
                }
                let away = normalize(away);
                // Pieces nearer the impact fly faster; every piece gets
                // at least 40% of the launch speed so nothing hangs.
                let dist = len(sub(center, impact_point));
                let max_dist = len(prop.half_extents) * 2.0 + 1e-4;
                let proximity = 1.0 - (dist / max_dist).clamp(0.0, 1.0);
                let piece_speed = speed * (0.4 + 0.6 * proximity);
                let velocity = [
                    away[0] * piece_speed + jitter(id, 0) * 0.15 * speed,
                    away[1] * piece_speed + jitter(id, 1) * 0.15 * speed,
                    away[2] * piece_speed + jitter(id, 2) * 0.15 * speed,
                ];
                pieces.push(Piece {
                    id,
                    center,
                    half_extents: half,
                    velocity,
                    angular_velocity: [
                        jitter(id, 3) * prop.plan.max_spin,
                        jitter(id, 4) * prop.plan.max_spin,
                        jitter(id, 5) * prop.plan.max_spin,
                    ],
                    // Every emitted grid cell has equal volume.
                    mass_fraction: 1.0 / total_cells as f32,
                });
                id += 1;
            }
        }
    }
    // Normalize mass fractions to account for floating-point drift.
    let kept_mass: f32 = pieces.iter().map(|p| p.mass_fraction).sum();
    let fold = 1.0 / kept_mass.max(1e-6);
    for p in pieces.iter_mut() {
        p.mass_fraction *= fold;
    }
    // Normalise the sum exactly (float drift): adjust the largest piece.
    let sum: f32 = pieces.iter().map(|p| p.mass_fraction).sum();
    if let Some(largest) = pieces
        .iter_mut()
        .max_by(|a, b| a.mass_fraction.partial_cmp(&b.mass_fraction).unwrap())
    {
        largest.mass_fraction += 1.0 - sum;
    }
    if pieces.iter().any(|piece| {
        piece
            .center
            .iter()
            .chain(piece.half_extents.iter())
            .chain(piece.velocity.iter())
            .chain(piece.angular_velocity.iter())
            .any(|value| !value.is_finite())
            || piece
                .hull_vertices()
                .iter()
                .flatten()
                .any(|value| !value.is_finite())
    }) {
        return Err(DestructibleError::InvalidInput(
            "derived piece geometry and motion must remain finite".into(),
        ));
    }
    Ok(FractureResult::Fractured { pieces })
}

// ---------------------------------------------------------------------------
// Play-loop runtime
// ---------------------------------------------------------------------------

/// One impact fed to the runtime in a tick: which prop was hit, how
/// hard (same force units as [`FracturePlan::fracture_threshold` —
/// the play seam derives it from the colliding bodies' relative
/// speed), where the hit landed, and which way the hitter travelled.
#[derive(Debug, Clone, PartialEq)]
pub struct Impact {
    /// Prop name, as registered with [`DestructibleRuntime::register`].
    pub prop_name: String,
    pub force: f32,
    pub point: [f32; 3],
    pub direction: [f32; 3],
}

/// One fracture produced by the runtime: the prop that broke and the
/// pieces it became. The play loop removes the prop's scene object
/// and spawns one object per piece (see `Piece::hull_vertices` for
/// the physics shape of each piece).
#[derive(Debug, Clone, PartialEq)]
pub struct FractureEvent {
    pub prop_name: String,
    pub pieces: Vec<Piece>,
}

/// Stateful play-loop registry of breakable props. The play loop
/// registers each destructible scene object once (at Play start),
/// then calls [`check_impacts`](Self::check_impacts) once per tick
/// with the tick's collision-derived impacts. A fractured prop is
/// removed from the registry by the impact that breaks it — it
/// cannot fracture twice.
#[derive(Debug, Clone, Default)]
pub struct DestructibleRuntime {
    props: HashMap<String, Prop>,
}

impl DestructibleRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a prop. Validates its fracture plan; an invalid plan
    /// is refused and the prop is not registered.
    pub fn register(&mut self, prop: Prop) -> Result<(), DestructibleError> {
        prop.plan.validate()?;
        self.props.insert(prop.name.clone(), prop);
        Ok(())
    }

    /// Remove a prop by name (e.g. when its scene object is deleted
    /// in the editor). Returns the prop, if it was registered.
    pub fn remove(&mut self, name: &str) -> Option<Prop> {
        self.props.remove(name)
    }

    /// Borrow a registered prop by name.
    pub fn prop(&self, name: &str) -> Option<&Prop> {
        self.props.get(name)
    }

    /// Number of registered props.
    pub fn prop_count(&self) -> usize {
        self.props.len()
    }

    /// Check one impact against the named prop. Returns `Ok(None)`
    /// when the prop is unknown or the impact is below its fracture
    /// threshold (the prop stays whole), `Ok(Some(event))` when it
    /// fractures (the prop is removed from the registry), and `Err`
    /// for non-finite / otherwise invalid impact data.
    pub fn impact(&mut self, impact: &Impact) -> Result<Option<FractureEvent>, DestructibleError> {
        let Some(prop) = self.props.get(&impact.prop_name).cloned() else {
            return Ok(None);
        };
        match fracture(
            &prop,
            impact.force,
            impact.point,
            impact.direction,
        )? {
            FractureResult::Intact { .. } => Ok(None),
            FractureResult::Fractured { pieces } => {
                self.props.remove(&impact.prop_name);
                Ok(Some(FractureEvent {
                    prop_name: impact.prop_name.clone(),
                    pieces,
                }))
            }
        }
    }

    /// Check a tick's impacts in order, collecting the fractures.
    /// An impact with invalid data is skipped (it never fractures a
    /// prop); unknown props are skipped too.
    pub fn check_impacts(&mut self, impacts: &[Impact]) -> Vec<FractureEvent> {
        let mut events = Vec::new();
        for impact in impacts {
            if let Ok(Some(event)) = self.impact(impact) {
                events.push(event);
            }
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crate_prop() -> Prop {
        Prop {
            name: "crate".into(),
            center: [0.0, 1.0, 0.0],
            half_extents: [1.0, 1.0, 1.0],
            plan: FracturePlan {
                piece_count: 8,
                fracture_threshold: 10.0,
                min_piece_speed: 2.0,
                max_piece_speed: 8.0,
                max_spin: 6.0,
            },
        }
    }

    #[test]
    fn soft_tap_stays_whole() {
        let prop = crate_prop();
        let r = fracture(&prop, 5.0, [0.0, 1.0, 1.0], [0.0, 0.0, -1.0]).unwrap();
        assert_eq!(r, FractureResult::Intact { impact_force: 5.0 });
        // Exactly at threshold fractures (>= threshold).
        let r = fracture(&prop, 10.0, [0.0, 1.0, 1.0], [0.0, 0.0, -1.0]).unwrap();
        assert!(matches!(r, FractureResult::Fractured { .. }));
    }

    #[test]
    fn hard_impact_spawns_planned_piece_count() {
        let prop = crate_prop();
        let r = fracture(&prop, 30.0, [0.0, 1.0, 1.0], [0.0, 0.0, -1.0]).unwrap();
        match r {
            FractureResult::Fractured { pieces } => {
                assert_eq!(pieces.len(), 8, "piece count must match the plan");
            }
            FractureResult::Intact { .. } => panic!("30 force must fracture a threshold-10 prop"),
        }
        // Other counts also exact.
        for count in [2u32, 3, 5, 12, 27] {
            let mut p = crate_prop();
            p.plan.piece_count = count;
            match fracture(&p, 30.0, [0.0, 1.0, 1.0], [0.0, 0.0, -1.0]).unwrap() {
                FractureResult::Fractured { pieces } => assert_eq!(pieces.len() as u32, count),
                _ => panic!("must fracture"),
            }
        }
    }

    #[test]
    fn prime_piece_count_covers_the_full_prop_volume() {
        let mut prop = crate_prop();
        prop.half_extents = [2.0, 1.0, 0.5];
        prop.plan.piece_count = 5;
        let pieces = match fracture(&prop, 30.0, [0.0, 1.0, 1.0], [0.0, 0.0, -1.0]).unwrap() {
            FractureResult::Fractured { pieces } => pieces,
            _ => panic!("must fracture"),
        };
        let covered_volume: f32 = pieces
            .iter()
            .map(|piece| {
                8.0 * piece.half_extents[0] * piece.half_extents[1] * piece.half_extents[2]
            })
            .sum();
        let original_volume =
            8.0 * prop.half_extents[0] * prop.half_extents[1] * prop.half_extents[2];
        assert_eq!(pieces.len(), 5);
        assert!((covered_volume - original_volume).abs() < 1e-5);
    }

    #[test]
    fn pieces_fly_apart_from_impact() {
        let prop = crate_prop();
        let impact = [0.0, 1.0, 1.0]; // hit on the +Z face
        let r = fracture(&prop, 30.0, impact, [0.0, 0.0, -1.0]).unwrap();
        let pieces = match r {
            FractureResult::Fractured { pieces } => pieces,
            _ => panic!("must fracture"),
        };
        for piece in &pieces {
            let away = sub(piece.center, impact);
            let dot: f32 = piece.velocity[0] * away[0]
                + piece.velocity[1] * away[1]
                + piece.velocity[2] * away[2];
            assert!(
                dot > 0.0,
                "piece {} velocity {:?} must point away from impact (dot {dot})",
                piece.id,
                piece.velocity
            );
            // Every piece actually moves.
            assert!(len(piece.velocity) > 0.5, "piece {} barely moves", piece.id);
        }
        // Mass fractions sum to 1.
        let sum: f32 = pieces.iter().map(|p| p.mass_fraction).sum();
        assert!((sum - 1.0).abs() < 1e-5, "mass fractions sum to {sum}");
        // Pieces stay inside the original prop bounds.
        for piece in &pieces {
            for ax in 0..3 {
                assert!(
                    piece.center[ax] - piece.half_extents[ax]
                        >= prop.center[ax] - prop.half_extents[ax] - 1e-5
                        && piece.center[ax] + piece.half_extents[ax]
                            <= prop.center[ax] + prop.half_extents[ax] + 1e-5,
                    "piece {} escapes the prop bounds on axis {ax}",
                    piece.id
                );
            }
            // Hull is a real 8-vertex box.
            assert_eq!(piece.hull_vertices().len(), 8);
        }
    }

    #[test]
    fn low_and_zero_speed_fragments_do_not_launch_toward_impact() {
        let impact = [0.0, 3.0, 0.0]; // above the prop; fragments lie below it
        for speed in [0.01, 0.0] {
            let mut prop = crate_prop();
            prop.plan.min_piece_speed = speed;
            prop.plan.max_piece_speed = speed;
            let pieces = match fracture(&prop, 10.0, impact, [0.0, -1.0, 0.0]).unwrap() {
                FractureResult::Fractured { pieces } => pieces,
                FractureResult::Intact { .. } => panic!("threshold impact must fracture"),
            };

            for piece in &pieces {
                let center_from_impact = sub(piece.center, impact);
                let dot: f32 = piece.velocity[0] * center_from_impact[0]
                    + piece.velocity[1] * center_from_impact[1]
                    + piece.velocity[2] * center_from_impact[2];
                assert!(
                    dot >= 0.0,
                    "speed {speed}: piece {} velocity {:?} points toward impact (dot {dot})",
                    piece.id,
                    piece.velocity
                );
                if speed == 0.0 {
                    assert_eq!(piece.velocity, [0.0; 3], "zero-speed plan stays at zero");
                }
            }
        }
    }

    #[test]
    fn harder_hits_fly_faster() {
        let prop = crate_prop();
        let speed_of = |force: f32| -> f32 {
            match fracture(&prop, force, [0.0, 1.0, 1.0], [0.0, 0.0, -1.0]).unwrap() {
                FractureResult::Fractured { pieces } => {
                    pieces.iter().map(|p| len(p.velocity)).sum::<f32>() / pieces.len() as f32
                }
                _ => 0.0,
            }
        };
        assert!(speed_of(30.0) > speed_of(10.0));
    }

    #[test]
    fn huge_finite_impact_direction_normalizes_without_overflow() {
        let mut prop = crate_prop();
        prop.center = [0.0; 3];
        let pieces = match fracture(&prop, 30.0, [-0.5, -0.5, -0.5], [f32::MAX, 0.0, 0.0]).unwrap()
        {
            FractureResult::Fractured { pieces } => pieces,
            FractureResult::Intact { .. } => panic!("30 force must fracture"),
        };

        assert_eq!(pieces[0].center, [-0.5, -0.5, -0.5]);
        assert!(
            pieces[0].velocity[0] > 0.0,
            "positive-X fallback direction must be preserved: {:?}",
            pieces[0].velocity
        );
    }

    #[test]
    fn deterministic_and_serde_round_trip() {
        let prop = crate_prop();
        let a = fracture(&prop, 25.0, [0.5, 1.0, 0.5], [0.0, -1.0, 0.0]).unwrap();
        let b = fracture(&prop, 25.0, [0.5, 1.0, 0.5], [0.0, -1.0, 0.0]).unwrap();
        assert_eq!(a, b);
        let json = serde_json::to_string(&prop).unwrap();
        let back: Prop = serde_json::from_str(&json).unwrap();
        assert_eq!(prop, back);
        let json = serde_json::to_string(&a).unwrap();
        let back: FractureResult = serde_json::from_str(&json).unwrap();
        assert_eq!(a, back);
    }

    #[test]
    fn invalid_plan_rejected() {
        let mut prop = crate_prop();
        prop.plan.piece_count = 1;
        assert!(fracture(&prop, 30.0, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).is_err());
        let mut prop = crate_prop();
        prop.plan.fracture_threshold = 0.0;
        assert!(fracture(&prop, 30.0, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).is_err());
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut prop = crate_prop();
            prop.plan.min_piece_speed = value;
            assert!(prop.plan.validate().is_err(), "min speed {value}");
            let mut prop = crate_prop();
            prop.plan.max_piece_speed = value;
            assert!(prop.plan.validate().is_err(), "max speed {value}");
            let mut prop = crate_prop();
            prop.plan.max_spin = value;
            assert!(prop.plan.validate().is_err(), "spin {value}");
        }
    }

    #[test]
    fn invalid_fracture_inputs_are_rejected() {
        let mut prop = crate_prop();
        prop.half_extents[0] = f32::NAN;
        assert!(fracture(&prop, 30.0, [0.0; 3], [0.0, 0.0, 1.0]).is_err());

        let mut prop = crate_prop();
        prop.half_extents[1] = -1.0;
        assert!(fracture(&prop, 30.0, [0.0; 3], [0.0, 0.0, 1.0]).is_err());

        let prop = crate_prop();
        assert!(fracture(&prop, f32::NAN, [0.0; 3], [0.0, 0.0, 1.0]).is_err());
        assert!(fracture(&prop, 30.0, [f32::INFINITY, 0.0, 0.0], [0.0, 0.0, 1.0]).is_err());
        assert!(fracture(&prop, 30.0, [0.0; 3], [0.0, f32::NEG_INFINITY, 1.0]).is_err());
    }

    #[test]
    fn non_finite_prop_center_is_rejected() {
        for invalid_center in [
            [f32::NAN, 0.0, 0.0],
            [0.0, f32::INFINITY, 0.0],
            [0.0, 0.0, f32::NEG_INFINITY],
        ] {
            let mut prop = crate_prop();
            prop.center = invalid_center;
            assert!(
                fracture(&prop, 30.0, [0.0; 3], [0.0, 0.0, 1.0]).is_err(),
                "center {invalid_center:?}"
            );
        }
    }

    #[test]
    fn finite_extents_that_overflow_derived_piece_geometry_are_rejected() {
        let mut prop = crate_prop();
        prop.half_extents = [f32::MAX, 1.0, 1.0];
        prop.plan.piece_count = 2;

        assert!(matches!(
            fracture(&prop, 30.0, [0.0; 3], [1.0, 0.0, 0.0]),
            Err(DestructibleError::InvalidInput(_))
        ));
    }
}

#[cfg(test)]
mod runtime_tests {
    use super::*;

    fn prop(name: &str) -> Prop {
        Prop {
            name: name.to_string(),
            center: [0.0, 0.0, 0.0],
            half_extents: [1.0, 1.0, 1.0],
            plan: FracturePlan::default(),
        }
    }

    #[test]
    fn runtime_fractures_above_threshold_and_removes_prop() {
        let mut runtime = DestructibleRuntime::new();
        runtime.register(prop("vase")).unwrap();
        assert_eq!(runtime.prop_count(), 1);
        // Soft tap: intact, prop stays.
        let tapped = runtime
            .impact(&Impact {
                prop_name: "vase".to_string(),
                force: 5.0,
                point: [0.0, 0.0, 0.0],
                direction: [1.0, 0.0, 0.0],
            })
            .unwrap();
        assert!(tapped.is_none());
        assert_eq!(runtime.prop_count(), 1);
        // Hard hit: fractures, prop is gone.
        let broken = runtime
            .impact(&Impact {
                prop_name: "vase".to_string(),
                force: 30.0,
                point: [0.0, 0.0, 0.0],
                direction: [1.0, 0.0, 0.0],
            })
            .unwrap()
            .expect("must fracture");
        assert_eq!(broken.prop_name, "vase");
        assert_eq!(broken.pieces.len(), 8);
        assert_eq!(runtime.prop_count(), 0);
        // A second hit on the same (now gone) prop does nothing.
        let again = runtime
            .impact(&Impact {
                prop_name: "vase".to_string(),
                force: 30.0,
                point: [0.0, 0.0, 0.0],
                direction: [1.0, 0.0, 0.0],
            })
            .unwrap();
        assert!(again.is_none());
    }

    #[test]
    fn check_impacts_skips_unknown_props_and_bad_data() {
        let mut runtime = DestructibleRuntime::new();
        runtime.register(prop("vase")).unwrap();
        let events = runtime.check_impacts(&[
            Impact {
                prop_name: "ghost".to_string(),
                force: 99.0,
                point: [0.0, 0.0, 0.0],
                direction: [1.0, 0.0, 0.0],
            },
            Impact {
                prop_name: "vase".to_string(),
                force: f32::NAN,
                point: [0.0, 0.0, 0.0],
                direction: [1.0, 0.0, 0.0],
            },
            Impact {
                prop_name: "vase".to_string(),
                force: 30.0,
                point: [0.0, 0.0, 0.0],
                direction: [1.0, 0.0, 0.0],
            },
        ]);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].prop_name, "vase");
    }

    #[test]
    fn register_refuses_an_invalid_plan() {
        let mut runtime = DestructibleRuntime::new();
        let mut bad = prop("bad");
        bad.plan.piece_count = 1;
        assert!(runtime.register(bad).is_err());
        assert_eq!(runtime.prop_count(), 0);
    }
}
