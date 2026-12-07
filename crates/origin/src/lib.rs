//! STANBEYOND Spark — origin crate (open-world item 47).
//!
//! Double-precision world positions plus floating-origin rebasing, so
//! worlds far bigger than float32 precision allows do not jitter at the
//! edges.
//!
//! The problem: a `f32` has ~7 decimal digits. At 100,000 world units
//! its spacing is ~0.0078 units, so sub-centimetre detail (and smooth
//! motion) is lost — objects visibly jitter. The fix: keep every world
//! position in `f64` (the simulation truth), keep a movable `origin`
//! also in `f64`, and hand the renderer only `f32` positions *relative
//! to the origin*. When the player drifts far from the origin, rebase:
//! move the origin to the player and subtract the same offset from
//! every render position. World positions never change; only the
//! origin — and therefore the small relative render values — move.
//!
//! Everything here is pure functions over `f64` positions plus one
//! small stateful manager, so it is fully testable headlessly. The
//! renderer consumes [`world_to_render`]; it never sees a raw `f64`
//! world coordinate cast straight to `f32`.
//!
//! UI seam: `rebase_threshold` is a dropdown in the editor (1,000 /
//! 5,000 / 10,000 units); the debug overlay can show the current
//! origin and the rebase count. No other UI exists here.

use serde::{Deserialize, Deserializer, Serialize};

/// Default distance (world units) the player may drift from the origin
/// before a rebase is triggered.
pub const DEFAULT_REBASE_THRESHOLD: f64 = 5_000.0;

/// A position in world space. Always `f64`: this is the simulation
/// truth and is never rounded for rendering.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WorldPos {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl WorldPos {
    pub fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    pub fn zero() -> Self {
        Self::new(0.0, 0.0, 0.0)
    }

    pub fn distance_to(&self, other: &WorldPos) -> f64 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        let dz = self.z - other.z;
        dx.hypot(dy).hypot(dz)
    }

    pub fn sub(&self, other: &WorldPos) -> WorldPos {
        WorldPos::new(self.x - other.x, self.y - other.y, self.z - other.z)
    }

    pub fn add(&self, other: &WorldPos) -> WorldPos {
        WorldPos::new(self.x + other.x, self.y + other.y, self.z + other.z)
    }
}

/// A position for the renderer: `f32`, always relative to the origin.
/// Small values near zero keep full `f32` precision.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RenderPos {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl RenderPos {
    pub fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }
}

/// Convert a world position to a render position relative to `origin`.
/// Pure function. The subtraction happens in `f64` *before* the `f32`
/// cast — that ordering is the whole fix.
pub fn world_to_render(world: WorldPos, origin: WorldPos) -> RenderPos {
    let rel = world.sub(&origin);
    RenderPos::new(rel.x as f32, rel.y as f32, rel.z as f32)
}

/// Inverse of [`world_to_render`]: rebuild the world position from a
/// render position and the origin it is relative to.
pub fn render_to_world(render: RenderPos, origin: WorldPos) -> WorldPos {
    WorldPos::new(
        origin.x + render.x as f64,
        origin.y + render.y as f64,
        origin.z + render.z as f64,
    )
}

/// The precision a naive `f64 -> f32` cast loses at `world`: the error
/// between the value and its round-trip through `f32`. Used by the
/// tests to prove the problem exists before proving the fix.
pub fn naive_f32_cast_error(value: f64) -> f64 {
    ((value as f32) as f64 - value).abs()
}

/// Compute a new origin by moving it to `new_origin` and return
/// `(new_origin, offset)` where `offset = new_origin - old_origin`.
/// Pure function: rebasing never changes any world position, it only
/// moves the reference point. Callers that cache render positions
/// subtract `offset` (as `f32`, via [`world_to_render`]) instead.
pub fn rebase_origin(origin: WorldPos, new_origin: WorldPos) -> (WorldPos, WorldPos) {
    (new_origin, new_origin.sub(&origin))
}

/// Recompute cached render positions from authoritative world positions
/// after an origin change. Prefer this to rebasing already-rounded `f32`
/// render positions when world coordinates are available.
pub fn recompute_render_positions(
    world_positions: &[WorldPos],
    origin: WorldPos,
) -> Vec<RenderPos> {
    world_positions
        .iter()
        .map(|world| world_to_render(*world, origin))
        .collect()
}

/// Lossily rebase cached `f32` render positions by a `f32` offset.
/// Precision already rounded into the cache cannot be recovered; prefer
/// [`recompute_render_positions`] from authoritative world coordinates.
#[deprecated(note = "lossy f32 rebasing; recompute from authoritative WorldPos values instead")]
pub fn rebase_render_positions(positions: &mut [RenderPos], offset: WorldPos) {
    let ox = offset.x as f32;
    let oy = offset.y as f32;
    let oz = offset.z as f32;
    for p in positions.iter_mut() {
        p.x -= ox;
        p.y -= oy;
        p.z -= oz;
    }
}

/// Stateful manager: holds the current origin and rebases it when the
/// player drifts beyond the threshold.
#[derive(Debug, Clone, Serialize)]
pub struct OriginManager {
    origin: WorldPos,
    rebase_threshold: f64,
    pub rebase_count: u64,
}

impl<'de> Deserialize<'de> for OriginManager {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct OriginManagerData {
            origin: WorldPos,
            rebase_threshold: f64,
            rebase_count: u64,
        }

        let data = OriginManagerData::deserialize(deserializer)?;
        if !(data.rebase_threshold.is_finite() && data.rebase_threshold > 0.0) {
            return Err(serde::de::Error::custom(
                "rebase_threshold must be finite and positive",
            ));
        }
        Ok(Self {
            origin: data.origin,
            rebase_threshold: data.rebase_threshold,
            rebase_count: data.rebase_count,
        })
    }
}

impl OriginManager {
    pub fn new(rebase_threshold: f64) -> Self {
        assert!(
            rebase_threshold.is_finite() && rebase_threshold > 0.0,
            "rebase_threshold must be finite and positive"
        );
        Self {
            origin: WorldPos::zero(),
            rebase_threshold,
            rebase_count: 0,
        }
    }

    pub fn with_defaults() -> Self {
        Self::new(DEFAULT_REBASE_THRESHOLD)
    }

    pub fn origin(&self) -> WorldPos {
        self.origin
    }

    pub fn rebase_threshold(&self) -> f64 {
        self.rebase_threshold
    }

    pub fn set_rebase_threshold(&mut self, threshold: f64) {
        assert!(
            threshold.is_finite() && threshold > 0.0,
            "rebase_threshold must be finite and positive"
        );
        self.rebase_threshold = threshold;
    }

    /// Render position of a world position under the current origin.
    pub fn to_render(&self, world: WorldPos) -> RenderPos {
        world_to_render(world, self.origin)
    }

    /// Rebuild a world position from a render position under the
    /// current origin.
    pub fn to_world(&self, render: RenderPos) -> WorldPos {
        render_to_world(render, self.origin)
    }

    /// True when `player` is far enough from the origin to need a rebase.
    pub fn needs_rebase(&self, player: WorldPos) -> bool {
        player.distance_to(&self.origin) > self.rebase_threshold
    }

    /// Rebase unconditionally: move the origin to `new_origin`.
    /// Returns the offset applied (`new_origin - old_origin`).
    pub fn rebase_to(&mut self, new_origin: WorldPos) -> WorldPos {
        let (_, offset) = rebase_origin(self.origin, new_origin);
        self.origin = new_origin;
        self.rebase_count += 1;
        offset
    }

    /// Rebase to the player's position if (and only if) the player has
    /// drifted beyond the threshold. Returns `Some(offset)` when a
    /// rebase happened, `None` otherwise.
    pub fn update(&mut self, player: WorldPos) -> Option<WorldPos> {
        if self.needs_rebase(player) {
            Some(self.rebase_to(player))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// f32 spacing at 100,000 is 2^-? 100_000 < 2^17, so spacing is
    /// 2^(17-24) = 0.0078125. A detail of 0.001 must be lost.
    #[test]
    fn naive_f32_cast_loses_precision_far_from_origin() {
        let world_x = 100_000.05_f64;
        let err = naive_f32_cast_error(world_x);
        assert!(
            err > 0.001,
            "expected a naive f32 cast at 100,000 to lose >0.001, got error {err}"
        );
        // And a small offset is swallowed entirely.
        let detail = 100_000.001_f64;
        assert_eq!(
            detail as f32, 100_000.0_f32,
            "0.001 detail must vanish in f32 at 100k"
        );
        // Near the origin the same cast is fine — the problem is distance.
        assert!(naive_f32_cast_error(0.05) < 1e-9);
    }

    #[test]
    fn rebased_render_position_keeps_precision_at_100k() {
        let origin = WorldPos::new(100_000.0, 0.0, 0.0);
        let world = WorldPos::new(100_000.05, 2.5, -3.25);
        let render = world_to_render(world, origin);
        assert!(
            (render.x - 0.05_f32).abs() < 1e-6,
            "render.x = {}",
            render.x
        );
        assert!((render.y - 2.5_f32).abs() < 1e-6);
        assert!((render.z + 3.25_f32).abs() < 1e-6);
        // Round-trip through the render position recovers the world
        // position to well under a millimetre.
        let back = render_to_world(render, origin);
        assert!(
            (back.x - world.x).abs() < 1e-4,
            "round-trip error {}",
            (back.x - world.x).abs()
        );
        assert!((back.y - world.y).abs() < 1e-6);
        assert!((back.z - world.z).abs() < 1e-6);
        // Without rebasing, the same round-trip loses the 0.05 detail.
        let naive = WorldPos::new((world.x as f32) as f64, world.y, world.z);
        assert!(
            (naive.x - world.x).abs() > 0.001,
            "naive cast should have lost precision, error {}",
            (naive.x - world.x).abs()
        );
    }

    #[test]
    fn rebase_threshold_gates_rebasing() {
        let mut mgr = OriginManager::new(5_000.0);
        assert_eq!(mgr.update(WorldPos::new(4_999.0, 0.0, 0.0)), None);
        assert_eq!(mgr.origin(), WorldPos::zero());
        assert_eq!(mgr.rebase_count, 0);
        let offset = mgr.update(WorldPos::new(5_001.0, 0.0, 0.0));
        assert!(
            offset.is_some(),
            "beyond the threshold a rebase must happen"
        );
        assert_eq!(mgr.origin(), WorldPos::new(5_001.0, 0.0, 0.0));
        assert_eq!(mgr.rebase_count, 1);
        // The offset is exactly new_origin - old_origin.
        assert_eq!(offset.unwrap(), WorldPos::new(5_001.0, 0.0, 0.0));
    }

    #[test]
    fn repeated_rebases_keep_positions_consistent() {
        let mut mgr = OriginManager::with_defaults();
        // Objects scattered around the world; their world positions are
        // the truth and must survive any number of rebases.
        let objects = vec![
            WorldPos::new(100_000.05, 10.0, -20.0),
            WorldPos::new(100_000.5, -5.5, 30.25),
            WorldPos::new(99_999.75, 0.0, 0.0),
        ];
        // Walk the player out in stages, rebasing each time the
        // threshold is crossed, and check every object round-trips.
        // Far objects round-trip only to f32 spacing at their distance
        // from the origin (~0.004 at 90k out — that is expected: only
        // objects near the player/origin need millimetre precision,
        // and the player is what the origin follows). The object right
        // next to the player must round-trip to < 1e-4.
        let mut player = WorldPos::zero();
        for _ in 0..12 {
            player = WorldPos::new(player.x + 10_000.0, player.y, player.z);
            mgr.update(player);
            for obj in &objects {
                let render = mgr.to_render(*obj);
                let back = mgr.to_world(render);
                assert!(
                    (back.x - obj.x).abs() < 0.01,
                    "after {} rebases, object {obj:?} round-tripped to {back:?}",
                    mgr.rebase_count,
                );
                assert!((back.y - obj.y).abs() < 1e-6);
                assert!((back.z - obj.z).abs() < 1e-6);
            }
            // Object 0.05 units from the player: millimetre precision.
            let near = WorldPos::new(player.x + 0.05, player.y, player.z);
            let render = mgr.to_render(near);
            let back = mgr.to_world(render);
            assert!(
                (back.x - near.x).abs() < 1e-4,
                "near-player object lost precision: {near:?} -> {back:?}"
            );
        }
        assert!(
            mgr.rebase_count >= 2,
            "expected several rebases, got {}",
            mgr.rebase_count
        );
        assert_eq!(mgr.origin(), player);
        // Render coords stay small (near the origin) even though the
        // world coords are ~120,000 out.
        let render = mgr.to_render(objects[0]);
        assert!(render.x.abs() < 25_000.0, "render.x = {}", render.x);
    }

    #[test]
    fn rebase_render_positions_shifts_cached_renders() {
        let origin = WorldPos::new(0.0, 0.0, 0.0);
        let world = WorldPos::new(6_000.0, 1.0, 2.0);
        let mut cached = vec![world_to_render(world, origin)];
        assert_eq!(cached[0].x, 6_000.0_f32);
        let (_, offset) = rebase_origin(origin, WorldPos::new(5_000.0, 0.0, 0.0));
        #[allow(deprecated)]
        rebase_render_positions(&mut cached, offset);
        assert!((cached[0].x - 1_000.0_f32).abs() < 1e-3);
        // The shifted cached value agrees with a fresh conversion.
        let fresh = world_to_render(world, WorldPos::new(5_000.0, 0.0, 0.0));
        assert_eq!(cached[0], fresh);
    }

    #[test]
    fn recompute_uses_authoritative_world_positions_after_rebase() {
        let worlds = [WorldPos::new(100_000.05, 0.0, 0.0)];
        let renders = recompute_render_positions(&worlds, WorldPos::new(100_000.0, 0.0, 0.0));
        assert!((renders[0].x - 0.05).abs() < 1e-6);
    }

    #[test]
    fn negative_far_positions_rebase_correctly() {
        let origin = WorldPos::new(-100_000.0, 0.0, 0.0);
        let world = WorldPos::new(-100_000.05, 0.0, 0.0);
        let render = world_to_render(world, origin);
        assert!(
            (render.x + 0.05_f32).abs() < 1e-6,
            "render.x = {}",
            render.x
        );
        let back = render_to_world(render, origin);
        assert!((back.x - world.x).abs() < 1e-4);
    }

    #[test]
    fn world_pos_arithmetic_is_exact_in_f64() {
        let a = WorldPos::new(100_000.05, 0.0, 0.0);
        let b = WorldPos::new(100_000.0, 0.0, 0.0);
        assert!((a.sub(&b).x - 0.05).abs() < 1e-9);
        assert!((a.distance_to(&b) - 0.05).abs() < 1e-9);
        assert_eq!(
            a.add(&WorldPos::new(1.0, 2.0, 3.0)),
            WorldPos::new(100_001.05, 2.0, 3.0)
        );
    }

    #[test]
    fn distance_to_large_finite_positions_does_not_overflow() {
        let a = WorldPos::new(1.0e200, 1.0e200, 0.0);
        let distance = a.distance_to(&WorldPos::zero());
        assert!(
            distance.is_finite(),
            "distance unexpectedly overflowed: {distance}"
        );
        assert!((distance / 1.0e200 - 2.0_f64.sqrt()).abs() < 1e-15);
    }

    #[test]
    fn deserialization_rejects_nonpositive_rebase_thresholds() {
        for threshold in [0.0, -1.0] {
            let json = format!(
                r#"{{"origin":{{"x":0.0,"y":0.0,"z":0.0}},"rebase_threshold":{threshold},"rebase_count":0}}"#
            );
            assert!(
                serde_json::from_str::<OriginManager>(&json).is_err(),
                "threshold {threshold} must be rejected"
            );
        }

        let valid = OriginManager::new(5_000.0);
        let json = serde_json::to_string(&valid).unwrap();
        let round_trip: OriginManager = serde_json::from_str(&json).unwrap();
        assert_eq!(round_trip.rebase_threshold(), 5_000.0);
    }

    #[test]
    fn manager_rejects_nonfinite_thresholds() {
        for threshold in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(
                std::panic::catch_unwind(|| OriginManager::new(threshold)).is_err(),
                "constructor must reject {threshold}"
            );

            let mut manager = OriginManager::new(5_000.0);
            assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                manager.set_rebase_threshold(threshold);
            }))
            .is_err(), "setter must reject {threshold}");
            assert_eq!(manager.rebase_threshold(), 5_000.0);
        }
    }
}
