//! Seamless interiors via portals (open-world item 54).
//!
//! Walk through a door into a building with no loading screen. A
//! doorway is a pair of linked portals; each side belongs to a cell
//! (a scene region — exterior, or one interior). Crossing a portal
//! plane switches the active cell and rebases the player transform.
//! Everything is a pure function over positions; the
//! `loading_screen_requested` flag on [`Player`] is never set by this
//! crate — traversal is streaming, never a load.
//!
//! Streaming integration: the interior cell's chunks are prefetched
//! through the [`ChunkPrefetcher`] trait. The world-streaming crate
//! (open-world foundation round) does not exist yet in this workspace,
//! so this crate defines the trait and the streaming worker implements
//! it — see README.md. This crate never depends on the streamer.

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PortalError {
    #[error("portal pair '{0}' / '{1}' do not link back to each other")]
    UnlinkedPair(String, String),
    #[error("portal '{0}' has non-positive half-width {1}")]
    BadHalfWidth(String, f32),
}

/// A 3D position / direction helper. Local copy so this crate has no
/// engine-core dependency; the editor maps between the two.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }
    pub fn sub(&self, other: &Vec3) -> Vec3 {
        Vec3::new(self.x - other.x, self.y - other.y, self.z - other.z)
    }
    pub fn add(&self, other: &Vec3) -> Vec3 {
        Vec3::new(self.x + other.x, self.y + other.y, self.z + other.z)
    }
    pub fn dot(&self, other: &Vec3) -> f32 {
        self.x * other.x + self.y * other.y + self.z * other.z
    }
    /// Rotate around the Y axis by `yaw_deg` (right-handed, degrees).
    /// x' = x cos + z sin, z' = -x sin + z cos.
    pub fn rotate_y(&self, yaw_deg: f32) -> Vec3 {
        let r = yaw_deg.to_radians();
        let (s, c) = (r.sin(), r.cos());
        Vec3::new(self.x * c + self.z * s, self.y, -self.x * s + self.z * c)
    }
}

/// A cell: a scene region. The exterior is one cell; each building
/// interior is its own cell. Cells are loaded/streamed independently.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cell {
    pub id: String,
    pub name: String,
}

impl Cell {
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self { id: id.into(), name: name.into() }
    }
}

/// One side of a doorway. The portal plane passes through `position`
/// with normal given by `yaw_deg` (forward = (sin yaw, 0, cos yaw));
/// the doorway opening is `half_width` to each side of the centre and
/// `height` tall. Crossing the plane *within* the opening, while the
/// player is in `from_cell`, teleports them to the linked portal's
/// cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Portal {
    pub id: String,
    pub from_cell: String,
    pub to_cell: String,
    pub position: Vec3,
    /// Yaw in degrees; the portal faces along (sin yaw, 0, cos yaw).
    pub yaw_deg: f32,
    pub half_width: f32,
    pub height: f32,
    /// Id of the portal on the other side of this doorway.
    pub link_id: String,
}

impl Portal {
    pub fn new(
        id: impl Into<String>,
        from_cell: impl Into<String>,
        to_cell: impl Into<String>,
        position: Vec3,
        yaw_deg: f32,
        half_width: f32,
        height: f32,
        link_id: impl Into<String>,
    ) -> Result<Self, PortalError> {
        if half_width <= 0.0 {
            return Err(PortalError::BadHalfWidth(id.into(), half_width));
        }
        Ok(Self {
            id: id.into(),
            from_cell: from_cell.into(),
            to_cell: to_cell.into(),
            position,
            yaw_deg,
            half_width,
            height,
            link_id: link_id.into(),
        })
    }

    /// Forward normal of the portal plane.
    pub fn normal(&self) -> Vec3 {
        let r = self.yaw_deg.to_radians();
        Vec3::new(r.sin(), 0.0, r.cos())
    }

    /// Right vector along the doorway (lateral axis).
    pub fn right(&self) -> Vec3 {
        let r = self.yaw_deg.to_radians();
        Vec3::new(r.cos(), 0.0, -r.sin())
    }

    /// Signed distance of a point from the portal plane.
    pub fn signed_distance(&self, p: &Vec3) -> f32 {
        p.sub(&self.position).dot(&self.normal())
    }

    /// Is the point inside the doorway opening (laterally + vertically)?
    pub fn within_opening(&self, p: &Vec3) -> bool {
        let rel = p.sub(&self.position);
        let lateral = rel.dot(&self.right()).abs();
        let vertical = rel.y;
        lateral <= self.half_width && vertical >= 0.0 && vertical <= self.height
    }

    /// Did the segment prev -> new cross this portal's plane, inside
    /// the opening? Crossing means the signed distance changes sign
    /// (or lands exactly on the plane from one side).
    pub fn crossed(&self, prev: &Vec3, new: &Vec3) -> bool {
        let d0 = self.signed_distance(prev);
        let d1 = self.signed_distance(new);
        if d0 == 0.0 || d1 == 0.0 {
            return d0 != d1 && self.within_opening(new);
        }
        (d0 < 0.0) != (d1 < 0.0) && self.within_opening(new)
    }
}

/// A doorway: two linked portals, one per side. `a` faces out of the
/// exterior cell into the interior; `b` faces back out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortalPair {
    pub a: Portal,
    pub b: Portal,
}

impl PortalPair {
    pub fn new(a: Portal, b: Portal) -> Result<Self, PortalError> {
        if a.link_id != b.id || b.link_id != a.id {
            return Err(PortalError::UnlinkedPair(a.id.clone(), b.id.clone()));
        }
        Ok(Self { a, b })
    }

    pub fn portals(&self) -> [&Portal; 2] {
        [&self.a, &self.b]
    }

    /// The portal on the far side of `portal`.
    pub fn other_side<'p>(&'p self, portal: &Portal) -> Option<&'p Portal> {
        if portal.id == self.a.id {
            Some(&self.b)
        } else if portal.id == self.b.id {
            Some(&self.a)
        } else {
            None
        }
    }
}

/// The player as the portal system sees them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Player {
    pub cell: String,
    pub position: Vec3,
    pub yaw_deg: f32,
    /// True only if a loading screen was requested. Portal traversal
    /// NEVER sets this — it must stay false across every crossing.
    pub loading_screen_requested: bool,
}

impl Player {
    pub fn new(cell: impl Into<String>, position: Vec3, yaw_deg: f32) -> Self {
        Self { cell: cell.into(), position, yaw_deg, loading_screen_requested: false }
    }
}

/// What happened when the player moved (if anything).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Crossing {
    pub portal_id: String,
    pub from_cell: String,
    pub to_cell: String,
}

/// Pure function: given the player's previous and new positions,
/// check every portal in `pairs`; if the player crossed exactly one
/// portal plane (from the cell that portal leaves), switch the active
/// cell and rebase the transform onto the linked portal.
///
/// Rebasing: the player's offset from the crossed portal, rotated by
/// the yaw difference between the two portals, is added to the linked
/// portal's position; the player's yaw is shifted by the same
/// difference. `loading_screen_requested` is never touched (stays
/// false). At most one crossing per call — if two planes were crossed
/// in one step (a huge step), the first match wins and the caller
/// should call again next step.
pub fn traverse(player: &Player, prev_pos: &Vec3, new_pos: &Vec3, pairs: &[PortalPair]) -> (Player, Option<Crossing>) {
    let mut out = player.clone();
    out.position = *new_pos;
    for pair in pairs {
        for portal in pair.portals() {
            if portal.from_cell != player.cell {
                continue;
            }
            if !portal.crossed(prev_pos, new_pos) {
                continue;
            }
            let target = pair.other_side(portal).expect("pair links are validated");
            // Rebase: offset from the crossed portal, rotated by the
            // yaw difference between the two sides of the doorway.
            let yaw_delta = target.yaw_deg - portal.yaw_deg;
            let offset = new_pos.sub(&portal.position).rotate_y(yaw_delta);
            out.position = target.position.add(&offset);
            out.yaw_deg = player.yaw_deg + yaw_delta;
            out.cell = target.from_cell.clone();
            // Deliberately NOT setting loading_screen_requested.
            return (
                out,
                Some(Crossing {
                    portal_id: portal.id.clone(),
                    from_cell: portal.from_cell.clone(),
                    to_cell: portal.to_cell.clone(),
                }),
            );
        }
    }
    (out, None)
}

// -- Streaming integration (trait; the streamer implements it) --------

/// What the portal system asks the world-streaming scheduler to do:
/// make sure the chunks of `cell_id` are loaded (or loading) before
/// the player gets there. Implemented by the world-streaming crate
/// when it lands; this crate only defines the contract.
pub trait ChunkPrefetcher {
    /// Request the chunks of `cell_id` (idempotent — repeat calls are
    /// cheap; the scheduler dedupes). Must never block on a load and
    /// must never request a loading screen.
    fn prefetch_cell(&mut self, cell_id: &str);
}

/// Prefetch plan for one portal: which cell to warm up, and why.
/// Pure data — the runtime hands it to its `ChunkPrefetcher`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrefetchPlan {
    pub cell_id: String,
    pub portal_id: String,
    pub reason: String,
}

/// Plan the prefetch for crossing `portal` (its destination cell).
pub fn plan_prefetch(portal: &Portal) -> PrefetchPlan {
    PrefetchPlan {
        cell_id: portal.to_cell.clone(),
        portal_id: portal.id.clone(),
        reason: format!("player near portal '{}'; warm up cell '{}'", portal.id, portal.to_cell),
    }
}

/// Ask the prefetcher to warm up the destination cell of every portal
/// the player is near (within `prefetch_dist_m` of the portal centre).
/// Returns the plans issued. Never touches a loading screen.
pub fn prefetch_nearby(
    player: &Player,
    pairs: &[PortalPair],
    prefetch_dist_m: f32,
    prefetcher: &mut impl ChunkPrefetcher,
) -> Vec<PrefetchPlan> {
    let mut plans = Vec::new();
    for pair in pairs {
        for portal in pair.portals() {
            if portal.from_cell != player.cell {
                continue;
            }
            let dx = player.position.x - portal.position.x;
            let dz = player.position.z - portal.position.z;
            if (dx * dx + dz * dz).sqrt() <= prefetch_dist_m {
                let plan = plan_prefetch(portal);
                prefetcher.prefetch_cell(&plan.cell_id);
                plans.push(plan);
            }
        }
    }
    plans
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exterior "village" at origin, interior "tavern" cell. Doorway
    /// on the x = 0 plane is modelled with yaw 90 (normal = +x):
    /// walking +x through x = 0 crosses it. The interior portal sits
    /// at (100, 0, 0) facing back (yaw 270, normal = -x).
    fn doorway() -> PortalPair {
        PortalPair::new(
            Portal::new("door-out", "village", "tavern", Vec3::new(0.0, 0.0, 0.0), 90.0, 1.5, 3.0, "door-in").unwrap(),
            Portal::new("door-in", "tavern", "village", Vec3::new(100.0, 0.0, 0.0), 270.0, 1.5, 3.0, "door-out").unwrap(),
        )
        .unwrap()
    }

    #[derive(Default)]
    struct RecordingPrefetcher {
        prefetched: Vec<String>,
    }
    impl ChunkPrefetcher for RecordingPrefetcher {
        fn prefetch_cell(&mut self, cell_id: &str) {
            self.prefetched.push(cell_id.to_string());
        }
    }

    #[test]
    fn crossing_the_portal_plane_switches_cells_exactly_once() {
        let pairs = vec![doorway()];
        let player = Player::new("village", Vec3::new(-1.0, 0.0, 0.0), 90.0);
        let prev = Vec3::new(-1.0, 0.0, 0.0);
        let new = Vec3::new(0.5, 0.0, 0.0);
        let (after, crossing) = traverse(&player, &prev, &new, &pairs);
        assert_eq!(after.cell, "tavern");
        assert_eq!(crossing, Some(Crossing { portal_id: "door-out".into(), from_cell: "village".into(), to_cell: "tavern".into() }));
        // A second traverse with the same step does not re-cross: the
        // player is now in "tavern" and door-out leaves "village".
        let (again, second) = traverse(&after, &prev, &new, &pairs);
        assert_eq!(again.cell, "tavern");
        assert_eq!(second, None);
    }

    #[test]
    fn player_transform_maps_to_the_right_interior_position() {
        let pairs = vec![doorway()];
        // Walk through 0.5 m past the door, 0.5 m to the side (z = 0.5,
        // inside the 1.5 m half-width). Yaw delta is 180, so the offset
        // flips: (+0.5, 0, +0.5) -> (-0.5, 0, -0.5) around (100,0,0).
        let player = Player::new("village", Vec3::new(-1.0, 0.0, 0.5), 90.0);
        let (after, _) = traverse(&player, &Vec3::new(-1.0, 0.0, 0.5), &Vec3::new(0.5, 0.0, 0.5), &pairs);
        assert_eq!(after.cell, "tavern");
        assert!((after.position.x - 99.5).abs() < 1e-5, "x = {}", after.position.x);
        assert!((after.position.z + 0.5).abs() < 1e-5, "z = {}", after.position.z);
        assert!((after.yaw_deg - 270.0).abs() < 1e-5, "yaw = {}", after.yaw_deg);
    }

    #[test]
    fn walking_back_returns_to_the_exterior() {
        let pairs = vec![doorway()];
        let player = Player::new("village", Vec3::new(-1.0, 0.0, 0.0), 90.0);
        let (inside, _) = traverse(&player, &Vec3::new(-1.0, 0.0, 0.0), &Vec3::new(0.5, 0.0, 0.0), &pairs);
        assert_eq!(inside.cell, "tavern");
        // Walk back through the interior door: from (99.5, 0, 0) the
        // player steps -x across x = 100 back into the village.
        let (outside, crossing) =
            traverse(&inside, &inside.position, &Vec3::new(100.5, 0.0, 0.0), &pairs);
        assert_eq!(outside.cell, "village");
        assert_eq!(crossing.unwrap().portal_id, "door-in");
        assert!((outside.position.x + 0.5).abs() < 1e-5, "x = {}", outside.position.x);
    }

    #[test]
    fn no_loading_screen_is_requested_during_traversal() {
        let pairs = vec![doorway()];
        let player = Player::new("village", Vec3::new(-1.0, 0.0, 0.0), 90.0);
        let (inside, _) = traverse(&player, &Vec3::new(-1.0, 0.0, 0.0), &Vec3::new(0.5, 0.0, 0.0), &pairs);
        assert!(!inside.loading_screen_requested);
        let (outside, _) = traverse(&inside, &inside.position, &Vec3::new(100.5, 0.0, 0.0), &pairs);
        assert!(!outside.loading_screen_requested);
        // Even a non-crossing step never requests one.
        let (still, _) = traverse(&player, &Vec3::new(-5.0, 0.0, 0.0), &Vec3::new(-4.0, 0.0, 0.0), &pairs);
        assert!(!still.loading_screen_requested);
        assert_eq!(still.cell, "village");
    }

    #[test]
    fn no_crossing_when_walking_past_the_doorway_or_alongside_it() {
        let pairs = vec![doorway()];
        let player = Player::new("village", Vec3::new(-1.0, 0.0, 5.0), 90.0);
        // Crosses the x = 0 plane but 5 m to the side — outside the
        // 1.5 m half-width opening, so no crossing.
        let (after, crossing) = traverse(&player, &Vec3::new(-1.0, 0.0, 5.0), &Vec3::new(0.5, 0.0, 5.0), &pairs);
        assert_eq!(after.cell, "village");
        assert_eq!(crossing, None);
        // Walking parallel to the plane (never crossing it) also stays.
        let (after2, _) = traverse(&player, &Vec3::new(-1.0, 0.0, 0.0), &Vec3::new(-1.0, 0.0, 1.0), &pairs);
        assert_eq!(after2.cell, "village");
    }

    #[test]
    fn prefetch_warms_the_interior_before_the_crossing() {
        let pairs = vec![doorway()];
        let player = Player::new("village", Vec3::new(-3.0, 0.0, 0.0), 90.0);
        let mut prefetcher = RecordingPrefetcher::default();
        let plans = prefetch_nearby(&player, &pairs, 5.0, &mut prefetcher);
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].cell_id, "tavern");
        assert_eq!(prefetcher.prefetched, vec!["tavern".to_string()]);
        // Far away, nothing is prefetched.
        let far = Player::new("village", Vec3::new(-50.0, 0.0, 0.0), 90.0);
        let mut prefetcher2 = RecordingPrefetcher::default();
        assert!(prefetch_nearby(&far, &pairs, 5.0, &mut prefetcher2).is_empty());
        assert!(prefetcher2.prefetched.is_empty());
    }

    #[test]
    fn portal_pair_rejects_unlinked_or_bad_portals() {
        let a = Portal::new("a", "village", "tavern", Vec3::new(0.0, 0.0, 0.0), 90.0, 1.5, 3.0, "b").unwrap();
        let b = Portal::new("b", "tavern", "village", Vec3::new(100.0, 0.0, 0.0), 270.0, 1.5, 3.0, "WRONG").unwrap();
        assert!(matches!(PortalPair::new(a, b), Err(PortalError::UnlinkedPair(_, _))));
        assert!(matches!(
            Portal::new("x", "village", "tavern", Vec3::new(0.0, 0.0, 0.0), 90.0, 0.0, 3.0, "y"),
            Err(PortalError::BadHalfWidth(_, _))
        ));
    }

    #[test]
    fn serde_round_trip_for_portal_pair_and_player() {
        let pair = doorway();
        let json = serde_json::to_string(&pair).unwrap();
        assert_eq!(serde_json::from_str::<PortalPair>(&json).unwrap(), pair);
        let player = Player::new("village", Vec3::new(0.0, 0.0, 0.0), 90.0);
        let json = serde_json::to_string(&player).unwrap();
        assert_eq!(serde_json::from_str::<Player>(&json).unwrap(), player);
    }
}
