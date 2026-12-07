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
//! through the [`ChunkPrefetcher`] trait, implemented against the
//! world-streaming scheduler by [`StreamingChunkPrefetcher`] (see
//! below). The world-streaming crate is the open-world foundation
//! round, and this crate drives its public scheduler API —
//! `request_chunks_for` under the `"portals"` owner — never its
//! internals. Prefetching never blocks on a load and never requests
//! a loading screen; the scheduler dedupes repeat calls.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use thiserror::Error;
use world_streaming::{ChunkId, StreamingScheduler};

#[derive(Debug, Error)]
pub enum PortalError {
    #[error("portal pair '{0}' / '{1}' do not link back to each other")]
    UnlinkedPair(String, String),
    #[error("portal '{0}' has non-positive half-width {1}")]
    BadHalfWidth(String, f32),
    #[error("portal '{0}' has invalid height {1}")]
    BadHeight(String, f32),
    #[error("portal '{0}' has a non-finite position component")]
    BadPosition(String),
    #[error("portal '{0}' has non-finite yaw {1}")]
    BadYaw(String, f32),
    #[error("portal pair cannot contain duplicate portal id '{0}'")]
    DuplicatePortalId(String),
    #[error("portal pair '{0}' / '{1}' have inconsistent from/to cells")]
    InconsistentCells(String, String),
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
        Self {
            id: id.into(),
            name: name.into(),
        }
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
        let id = id.into();
        if !position.x.is_finite() || !position.y.is_finite() || !position.z.is_finite() {
            return Err(PortalError::BadPosition(id.clone()));
        }
        if !yaw_deg.is_finite() {
            return Err(PortalError::BadYaw(id.clone(), yaw_deg));
        }
        if !half_width.is_finite() || half_width <= 0.0 {
            return Err(PortalError::BadHalfWidth(id, half_width));
        }
        if !height.is_finite() || height <= 0.0 {
            return Err(PortalError::BadHeight(id, height));
        }
        Ok(Self {
            id,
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
        self.signed_distance_wide(p) as f32
    }

    fn signed_distance_wide(&self, p: &Vec3) -> f64 {
        let normal = self.normal();
        (p.x as f64 - self.position.x as f64) * normal.x as f64
            + (p.y as f64 - self.position.y as f64) * normal.y as f64
            + (p.z as f64 - self.position.z as f64) * normal.z as f64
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
        let d0 = self.signed_distance_wide(prev);
        let d1 = self.signed_distance_wide(new);
        if !d0.is_finite() || !d1.is_finite() {
            return false;
        }
        if d0 == 0.0 {
            // The segment starts on the plane, so its intersection is
            // `prev`; do not lose a real traversal on the next step.
            return d1 != 0.0 && self.within_opening(prev);
        }
        if d1 == 0.0 {
            return self.within_opening(new);
        }
        if (d0 < 0.0) == (d1 < 0.0) {
            return false;
        }
        let t = d0 / (d0 - d1);
        let crossing = Vec3::new(
            (prev.x as f64 + (new.x as f64 - prev.x as f64) * t) as f32,
            (prev.y as f64 + (new.y as f64 - prev.y as f64) * t) as f32,
            (prev.z as f64 + (new.z as f64 - prev.z as f64) * t) as f32,
        );
        self.within_opening(&crossing)
    }
}

/// A doorway: two linked portals, one per side. `a` faces out of the
/// exterior cell into the interior; `b` faces back out.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PortalPair {
    pub a: Portal,
    pub b: Portal,
}

impl<'de> Deserialize<'de> for PortalPair {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct PairFields {
            a: Portal,
            b: Portal,
        }

        let fields = PairFields::deserialize(deserializer)?;
        Self::new(fields.a, fields.b)
            .map_err(|error| <D::Error as serde::de::Error>::custom(error.to_string()))
    }
}

impl PortalPair {
    pub fn new(a: Portal, b: Portal) -> Result<Self, PortalError> {
        let pair = Self { a, b };
        pair.validate()?;
        Ok(pair)
    }

    fn validate(&self) -> Result<(), PortalError> {
        for portal in [&self.a, &self.b] {
            if !portal.position.x.is_finite()
                || !portal.position.y.is_finite()
                || !portal.position.z.is_finite()
            {
                return Err(PortalError::BadPosition(portal.id.clone()));
            }
            if !portal.yaw_deg.is_finite() {
                return Err(PortalError::BadYaw(portal.id.clone(), portal.yaw_deg));
            }
            if !portal.half_width.is_finite() || portal.half_width <= 0.0 {
                return Err(PortalError::BadHalfWidth(
                    portal.id.clone(),
                    portal.half_width,
                ));
            }
            if !portal.height.is_finite() || portal.height <= 0.0 {
                return Err(PortalError::BadHeight(portal.id.clone(), portal.height));
            }
        }
        if self.a.id == self.b.id {
            return Err(PortalError::DuplicatePortalId(self.a.id.clone()));
        }
        if self.a.link_id != self.b.id || self.b.link_id != self.a.id {
            return Err(PortalError::UnlinkedPair(
                self.a.id.clone(),
                self.b.id.clone(),
            ));
        }
        if self.a.from_cell != self.b.to_cell || self.a.to_cell != self.b.from_cell {
            return Err(PortalError::InconsistentCells(
                self.a.id.clone(),
                self.b.id.clone(),
            ));
        }
        Ok(())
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
        Self {
            cell: cell.into(),
            position,
            yaw_deg,
            loading_screen_requested: false,
        }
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
pub fn traverse(
    player: &Player,
    prev_pos: &Vec3,
    new_pos: &Vec3,
    pairs: &[PortalPair],
) -> (Player, Option<Crossing>) {
    let mut out = player.clone();
    out.position = *new_pos;
    for pair in pairs {
        if pair.validate().is_err() {
            continue;
        }
        for portal in pair.portals() {
            if portal.from_cell != player.cell {
                continue;
            }
            if !portal.crossed(prev_pos, new_pos) {
                continue;
            }
            let Some(target) = pair.other_side(portal) else {
                continue;
            };
            // Rebase: offset from the crossed portal, rotated by the
            // yaw difference between the two sides of the doorway.
            // Use f64 intermediates because finite f32 inputs can produce
            // an overflowing f32 difference before the final mapping.
            let yaw_delta = (target.yaw_deg.rem_euclid(360.0) - portal.yaw_deg.rem_euclid(360.0))
                .rem_euclid(360.0);
            let yaw_radians = (yaw_delta as f64).to_radians();
            let (sin_yaw, cos_yaw) = yaw_radians.sin_cos();
            let offset_x = new_pos.x as f64 - portal.position.x as f64;
            let offset_y = new_pos.y as f64 - portal.position.y as f64;
            let offset_z = new_pos.z as f64 - portal.position.z as f64;
            let mapped = [
                target.position.x as f64 + offset_x * cos_yaw + offset_z * sin_yaw,
                target.position.y as f64 + offset_y,
                target.position.z as f64 - offset_x * sin_yaw + offset_z * cos_yaw,
            ];
            let max_f32 = f32::MAX as f64;
            if mapped
                .iter()
                .any(|component| !component.is_finite() || component.abs() > max_f32)
            {
                // Reject this traversal rather than returning an invalid pose.
                continue;
            }
            out.position = Vec3::new(mapped[0] as f32, mapped[1] as f32, mapped[2] as f32);
            out.yaw_deg = (player.yaw_deg.rem_euclid(360.0) + yaw_delta).rem_euclid(360.0);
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

// -- Streaming integration (trait + scheduler implementation) ------

/// What the portal system asks the world-streaming scheduler to do:
/// make sure the chunks of `cell_id` are loaded (or loading) before
/// the player gets there. Implemented by [`StreamingChunkPrefetcher`]
/// against the real world-streaming scheduler; games with their own
/// streamer can implement the trait instead.
pub trait ChunkPrefetcher {
    /// Request the chunks of `cell_id` (idempotent — repeat calls are
    /// cheap; the scheduler dedupes). Must never block on a load and
    /// must never request a loading screen.
    fn prefetch_cell(&mut self, cell_id: &str);
}

/// A [`ChunkPrefetcher`] implemented against the real
/// world-streaming [`StreamingScheduler`].
///
/// The scheduler works in chunks, not cells, so the game registers
/// which chunks each cell covers ([`register_cell`](Self::register_cell)
/// or [`register_cell_around`](Self::register_cell_around));
/// `prefetch_cell` then requests those chunks **plus their
/// neighbours** (a Chebyshev ring of [`neighbour_radius`](Self::neighbour_radius)
/// chunks around each cell chunk, 1 by default) under the
/// `"portals"` owner, so walking through the door lands in loaded
/// ground on both sides. The requests are explicit: the chunks stay
/// wanted until released (see `StreamingScheduler::release_chunks_for`
/// with owner `"portals"`), even if the player walks away — release
/// them when the player leaves the cell behind.
///
/// A cell id with no registration prefetches nothing: a bare id
/// cannot be mapped to chunks without layout data, and guessing
/// would warm the wrong ground.
pub struct StreamingChunkPrefetcher<'a> {
    scheduler: &'a mut StreamingScheduler,
    /// Cell id -> chunks the cell covers.
    cells: HashMap<String, Vec<ChunkId>>,
    /// Neighbour ring prefetched around every cell chunk, in chunks
    /// (Chebyshev distance; 1 = the 8 surrounding chunks).
    pub neighbour_radius: i32,
}

impl<'a> StreamingChunkPrefetcher<'a> {
    pub fn new(scheduler: &'a mut StreamingScheduler) -> Self {
        Self {
            scheduler,
            cells: HashMap::new(),
            neighbour_radius: 1,
        }
    }

    /// Register the chunks one cell covers, by chunk id.
    pub fn register_cell(&mut self, cell_id: impl Into<String>, chunks: Vec<ChunkId>) {
        self.cells.insert(cell_id.into(), chunks);
    }

    /// Register a cell by its world-space centre: the cell covers
    /// every chunk within `radius_chunks` (Chebyshev) of the chunk
    /// containing `center_world`. A non-finite centre or a negative
    /// radius registers nothing.
    pub fn register_cell_around(
        &mut self,
        cell_id: impl Into<String>,
        center_world: (f64, f64),
        radius_chunks: i32,
    ) {
        if radius_chunks < 0 {
            return;
        }
        let Ok(center) = ChunkId::from_world(
            center_world.0,
            center_world.1,
            self.scheduler.chunk_size(),
        ) else {
            return;
        };
        let mut chunks = Vec::new();
        for dx in -radius_chunks..=radius_chunks {
            for dz in -radius_chunks..=radius_chunks {
                if let (Some(x), Some(z)) =
                    (center.x.checked_add(dx), center.z.checked_add(dz))
                {
                    chunks.push(ChunkId::new(x, z));
                }
            }
        }
        self.cells.insert(cell_id.into(), chunks);
    }

    /// Chunks registered for a cell, if any.
    pub fn cell_chunks(&self, cell_id: &str) -> Option<&[ChunkId]> {
        self.cells.get(cell_id).map(Vec::as_slice)
    }

    /// The scheduler this prefetcher drives.
    pub fn scheduler(&self) -> &StreamingScheduler {
        self.scheduler
    }

    /// Mutable access to the scheduler (e.g. to release the
    /// `"portals"` owner when the player leaves the cell behind).
    pub fn scheduler_mut(&mut self) -> &mut StreamingScheduler {
        self.scheduler
    }
}

impl ChunkPrefetcher for StreamingChunkPrefetcher<'_> {
    fn prefetch_cell(&mut self, cell_id: &str) {
        let Some(chunks) = self.cells.get(cell_id).cloned() else {
            return;
        };
        let radius = self.neighbour_radius.max(0);
        let mut wanted: Vec<ChunkId> = Vec::new();
        for chunk in &chunks {
            for dx in -radius..=radius {
                for dz in -radius..=radius {
                    if let (Some(x), Some(z)) =
                        (chunk.x.checked_add(dx), chunk.z.checked_add(dz))
                    {
                        let id = ChunkId::new(x, z);
                        if !wanted.contains(&id) {
                            wanted.push(id);
                        }
                    }
                }
            }
        }
        self.scheduler.request_chunks_for("portals", &wanted);
    }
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
        reason: format!(
            "player near portal '{}'; warm up cell '{}'",
            portal.id, portal.to_cell
        ),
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
        if pair.validate().is_err() {
            continue;
        }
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
            Portal::new(
                "door-out",
                "village",
                "tavern",
                Vec3::new(0.0, 0.0, 0.0),
                90.0,
                1.5,
                3.0,
                "door-in",
            )
            .unwrap(),
            Portal::new(
                "door-in",
                "tavern",
                "village",
                Vec3::new(100.0, 0.0, 0.0),
                270.0,
                1.5,
                3.0,
                "door-out",
            )
            .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn constructor_rejects_invalid_half_widths() {
        for half_width in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(
                matches!(
                    Portal::new(
                        "invalid",
                        "from",
                        "to",
                        Vec3::new(0.0, 0.0, 0.0),
                        0.0,
                        half_width,
                        1.0,
                        "link"
                    ),
                    Err(PortalError::BadHalfWidth(_, _))
                ),
                "accepted half_width={half_width}"
            );
        }
    }

    #[test]
    fn constructor_rejects_invalid_heights() {
        for height in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(
                matches!(
                    Portal::new(
                        "invalid",
                        "from",
                        "to",
                        Vec3::new(0.0, 0.0, 0.0),
                        0.0,
                        1.0,
                        height,
                        "link"
                    ),
                    Err(PortalError::BadHeight(_, _))
                ),
                "accepted height={height}"
            );
        }
    }

    #[test]
    fn constructor_and_pair_validation_reject_non_finite_pose() {
        for position in [
            Vec3::new(f32::NAN, 0.0, 0.0),
            Vec3::new(0.0, f32::INFINITY, 0.0),
            Vec3::new(0.0, 0.0, f32::NEG_INFINITY),
        ] {
            assert!(matches!(
                Portal::new("invalid", "from", "to", position, 0.0, 1.0, 2.0, "link"),
                Err(PortalError::BadPosition(_))
            ));
        }
        for yaw in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(matches!(
                Portal::new(
                    "invalid",
                    "from",
                    "to",
                    Vec3::new(0.0, 0.0, 0.0),
                    yaw,
                    1.0,
                    2.0,
                    "link"
                ),
                Err(PortalError::BadYaw(_, _))
            ));
        }

        let mut bad_position = doorway();
        bad_position.a.position.y = f32::NAN;
        assert!(matches!(
            bad_position.validate(),
            Err(PortalError::BadPosition(_))
        ));

        let mut bad_yaw = doorway();
        bad_yaw.b.yaw_deg = f32::INFINITY;
        assert!(matches!(bad_yaw.validate(), Err(PortalError::BadYaw(_, _))));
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
        assert_eq!(
            crossing,
            Some(Crossing {
                portal_id: "door-out".into(),
                from_cell: "village".into(),
                to_cell: "tavern".into()
            })
        );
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
        let (after, _) = traverse(
            &player,
            &Vec3::new(-1.0, 0.0, 0.5),
            &Vec3::new(0.5, 0.0, 0.5),
            &pairs,
        );
        assert_eq!(after.cell, "tavern");
        assert!(
            (after.position.x - 99.5).abs() < 1e-5,
            "x = {}",
            after.position.x
        );
        assert!(
            (after.position.z + 0.5).abs() < 1e-5,
            "z = {}",
            after.position.z
        );
        assert!(
            (after.yaw_deg - 270.0).abs() < 1e-5,
            "yaw = {}",
            after.yaw_deg
        );
    }

    #[test]
    fn walking_back_returns_to_the_exterior() {
        let pairs = vec![doorway()];
        let player = Player::new("village", Vec3::new(-1.0, 0.0, 0.0), 90.0);
        let (inside, _) = traverse(
            &player,
            &Vec3::new(-1.0, 0.0, 0.0),
            &Vec3::new(0.5, 0.0, 0.0),
            &pairs,
        );
        assert_eq!(inside.cell, "tavern");
        // Walk back through the interior door: from (99.5, 0, 0) the
        // player steps -x across x = 100 back into the village.
        let (outside, crossing) = traverse(
            &inside,
            &inside.position,
            &Vec3::new(100.5, 0.0, 0.0),
            &pairs,
        );
        assert_eq!(outside.cell, "village");
        assert_eq!(crossing.unwrap().portal_id, "door-in");
        assert!(
            (outside.position.x + 0.5).abs() < 1e-5,
            "x = {}",
            outside.position.x
        );
    }

    #[test]
    fn no_loading_screen_is_requested_during_traversal() {
        let pairs = vec![doorway()];
        let player = Player::new("village", Vec3::new(-1.0, 0.0, 0.0), 90.0);
        let (inside, _) = traverse(
            &player,
            &Vec3::new(-1.0, 0.0, 0.0),
            &Vec3::new(0.5, 0.0, 0.0),
            &pairs,
        );
        assert!(!inside.loading_screen_requested);
        let (outside, _) = traverse(
            &inside,
            &inside.position,
            &Vec3::new(100.5, 0.0, 0.0),
            &pairs,
        );
        assert!(!outside.loading_screen_requested);
        // Even a non-crossing step never requests one.
        let (still, _) = traverse(
            &player,
            &Vec3::new(-5.0, 0.0, 0.0),
            &Vec3::new(-4.0, 0.0, 0.0),
            &pairs,
        );
        assert!(!still.loading_screen_requested);
        assert_eq!(still.cell, "village");
    }

    #[test]
    fn no_crossing_when_walking_past_the_doorway_or_alongside_it() {
        let pairs = vec![doorway()];
        let player = Player::new("village", Vec3::new(-1.0, 0.0, 5.0), 90.0);
        // Crosses the x = 0 plane but 5 m to the side — outside the
        // 1.5 m half-width opening, so no crossing.
        let (after, crossing) = traverse(
            &player,
            &Vec3::new(-1.0, 0.0, 5.0),
            &Vec3::new(0.5, 0.0, 5.0),
            &pairs,
        );
        assert_eq!(after.cell, "village");
        assert_eq!(crossing, None);
        // Walking parallel to the plane (never crossing it) also stays.
        let (after2, _) = traverse(
            &player,
            &Vec3::new(-1.0, 0.0, 0.0),
            &Vec3::new(-1.0, 0.0, 1.0),
            &pairs,
        );
        assert_eq!(after2.cell, "village");
    }

    #[test]
    fn starting_on_the_plane_and_moving_through_the_opening_is_a_crossing() {
        let pair = doorway();
        let portal = &pair.a;
        let on_plane = Vec3::new(0.0, 0.0, 0.0);
        let beyond = Vec3::new(0.5, 0.0, 0.0);
        assert!(portal.crossed(&on_plane, &beyond));
        assert!(!portal.crossed(&on_plane, &on_plane));
        assert!(portal.crossed(&Vec3::new(-0.5, 0.0, 0.0), &Vec3::new(0.0, 0.0, 0.0)));

        let player = Player::new("village", on_plane, 90.0);
        let (after, crossing) = traverse(&player, &on_plane, &beyond, &[pair]);
        assert_eq!(after.cell, "tavern");
        assert_eq!(crossing.unwrap().portal_id, "door-out");
    }

    #[test]
    fn crossing_checks_the_segment_plane_intersection() {
        let pair = doorway();
        let portal = &pair.a;
        // The endpoint is inside, but the segment crosses the plane
        // two metres outside the one-and-a-half-metre doorway.
        assert!(!portal.crossed(&Vec3::new(-1.0, 0.0, 4.0), &Vec3::new(1.0, 0.0, 0.0)));
        // Conversely, an endpoint can be outside after the segment has
        // passed through the opening; the crossing itself is what counts.
        assert!(portal.crossed(&Vec3::new(-0.1, 0.0, 0.0), &Vec3::new(10.0, 0.0, 4.0)));
    }

    #[test]
    fn crossing_handles_finite_extreme_coordinates() {
        let pair = PortalPair::new(
            Portal::new(
                "extreme",
                "village",
                "tavern",
                Vec3::new(-f32::MAX, 0.0, 0.0),
                90.0,
                1.0,
                2.0,
                "return",
            )
            .unwrap(),
            Portal::new(
                "return",
                "tavern",
                "village",
                Vec3::new(0.0, 0.0, 0.0),
                270.0,
                1.0,
                2.0,
                "extreme",
            )
            .unwrap(),
        )
        .unwrap();
        let prev = Vec3::new(f32::MAX, 0.0, 0.0);
        let new = Vec3::new(-f32::MAX, 0.0, 0.0);
        assert!(pair.a.crossed(&prev, &new));

        let player = Player::new("village", prev, 90.0);
        let (after, crossing) = traverse(&player, &prev, &new, &[pair]);
        assert_eq!(after.cell, "tavern");
        assert_eq!(crossing.unwrap().portal_id, "extreme");
    }

    #[test]
    fn rebase_handles_finite_extreme_coordinates_without_overflow() {
        let pair = PortalPair::new(
            Portal::new(
                "extreme",
                "village",
                "tavern",
                Vec3::new(-f32::MAX, 0.0, 0.0),
                90.0,
                1.0,
                2.0,
                "return",
            )
            .unwrap(),
            Portal::new(
                "return",
                "tavern",
                "village",
                Vec3::new(f32::MAX, 0.0, 0.0),
                270.0,
                1.0,
                2.0,
                "extreme",
            )
            .unwrap(),
        )
        .unwrap();
        let prev = Vec3::new(-f32::MAX, 0.0, 0.0);
        let new = Vec3::new(f32::MAX, 0.0, 0.0);
        let player = Player::new("village", prev, 0.0);

        let (after, crossing) = traverse(&player, &prev, &new, &[pair]);

        assert!(crossing.is_some());
        assert_eq!(after.cell, "tavern");
        assert!(after.position.x.is_finite());
        assert!(after.position.y.is_finite());
        assert!(after.position.z.is_finite());
        assert_eq!(after.position.x, -f32::MAX);
        assert_eq!(after.position.y, 0.0);
        assert!(after.position.z.abs() <= f32::MAX * 1.0e-12);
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
    fn streaming_prefetcher_warms_destination_cell_plus_neighbours() {
        use world_streaming::{ChunkId, StreamingScheduler};
        let mut scheduler = StreamingScheduler::with_defaults();
        // The tavern interior sits in chunk (1, 0) (chunk size 64 m).
        let mut prefetcher = StreamingChunkPrefetcher::new(&mut scheduler);
        prefetcher.register_cell("tavern", vec![ChunkId::new(1, 0)]);
        prefetcher.prefetch_cell("tavern");
        let wanted = prefetcher.scheduler().wanted_chunks();
        // The cell chunk plus its 8 neighbours: the 3x3 ring.
        assert_eq!(wanted.len(), 9, "wanted chunks: {wanted:?}");
        for dx in -1..=1 {
            for dz in -1..=1 {
                assert!(
                    wanted.contains(&ChunkId::new(1 + dx, dz)),
                    "neighbour chunk (1+{dx}, {dz}) must be wanted"
                );
            }
        }
        // Idempotent: a repeat call adds nothing.
        prefetcher.prefetch_cell("tavern");
        assert_eq!(prefetcher.scheduler().wanted_chunks().len(), 9);
        // An unregistered cell prefetches nothing (no guessing).
        prefetcher.prefetch_cell("cell-nobody-registered");
        assert_eq!(prefetcher.scheduler().wanted_chunks().len(), 9);
        // Release the portal owner: the chunks stop being wanted.
        let wanted = prefetcher.scheduler().wanted_chunks();
        prefetcher
            .scheduler_mut()
            .release_chunks_for("portals", &wanted);
        assert!(prefetcher.scheduler().wanted_chunks().is_empty());
    }

    #[test]
    fn streaming_prefetcher_registers_cells_by_world_centre() {
        use world_streaming::{ChunkId, StreamingScheduler};
        let mut scheduler = StreamingScheduler::with_defaults();
        let mut prefetcher = StreamingChunkPrefetcher::new(&mut scheduler);
        // Centre (100, 0) is chunk (1, 0) at 64 m chunks; radius 0
        // registers exactly that chunk.
        prefetcher.register_cell_around("tavern", (100.0, 0.0), 0);
        assert_eq!(
            prefetcher.cell_chunks("tavern"),
            Some([ChunkId::new(1, 0)].as_slice())
        );
        // Radius 1 registers the 3x3 block around it.
        prefetcher.register_cell_around("village", (0.0, 0.0), 1);
        assert_eq!(prefetcher.cell_chunks("village").unwrap().len(), 9);
        // A bad centre / negative radius registers nothing.
        prefetcher.register_cell_around("bad", (f64::NAN, 0.0), 0);
        assert_eq!(prefetcher.cell_chunks("bad"), None);
        prefetcher.register_cell_around("bad2", (0.0, 0.0), -1);
        assert_eq!(prefetcher.cell_chunks("bad2"), None);
    }

    #[test]
    fn prefetch_nearby_drives_the_streaming_scheduler_on_approach() {
        use world_streaming::{ChunkId, StreamingScheduler};
        let pairs = vec![doorway()];
        let mut scheduler = StreamingScheduler::with_defaults();
        let mut prefetcher = StreamingChunkPrefetcher::new(&mut scheduler);
        prefetcher.register_cell("tavern", vec![ChunkId::new(1, 0)]);
        // Player 3 m from the door: on approach, the destination
        // cell + neighbours are wanted in the real scheduler.
        let player = Player::new("village", Vec3::new(-3.0, 0.0, 0.0), 90.0);
        let plans = prefetch_nearby(&player, &pairs, 5.0, &mut prefetcher);
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].cell_id, "tavern");
        assert_eq!(prefetcher.scheduler().wanted_chunks().len(), 9);
        // Far away, nothing is prefetched and nothing is wanted.
        let mut scheduler2 = StreamingScheduler::with_defaults();
        let mut prefetcher2 = StreamingChunkPrefetcher::new(&mut scheduler2);
        prefetcher2.register_cell("tavern", vec![ChunkId::new(1, 0)]);
        let far = Player::new("village", Vec3::new(-50.0, 0.0, 0.0), 90.0);
        assert!(prefetch_nearby(&far, &pairs, 5.0, &mut prefetcher2).is_empty());
        assert!(prefetcher2.scheduler().wanted_chunks().is_empty());
    }

    #[test]
    fn portal_pair_rejects_unlinked_or_bad_portals() {
        let a = Portal::new(
            "a",
            "village",
            "tavern",
            Vec3::new(0.0, 0.0, 0.0),
            90.0,
            1.5,
            3.0,
            "b",
        )
        .unwrap();
        let b = Portal::new(
            "b",
            "tavern",
            "village",
            Vec3::new(100.0, 0.0, 0.0),
            270.0,
            1.5,
            3.0,
            "WRONG",
        )
        .unwrap();
        assert!(matches!(
            PortalPair::new(a, b),
            Err(PortalError::UnlinkedPair(_, _))
        ));
        assert!(matches!(
            Portal::new(
                "x",
                "village",
                "tavern",
                Vec3::new(0.0, 0.0, 0.0),
                90.0,
                0.0,
                3.0,
                "y"
            ),
            Err(PortalError::BadHalfWidth(_, _))
        ));

        let a = Portal::new(
            "a",
            "village",
            "tavern",
            Vec3::new(0.0, 0.0, 0.0),
            90.0,
            1.5,
            3.0,
            "b",
        )
        .unwrap();
        let b = Portal::new(
            "b",
            "other",
            "village",
            Vec3::new(100.0, 0.0, 0.0),
            270.0,
            1.5,
            3.0,
            "a",
        )
        .unwrap();
        assert!(matches!(
            PortalPair::new(a, b),
            Err(PortalError::InconsistentCells(_, _))
        ));

        let a = Portal::new(
            "same",
            "village",
            "tavern",
            Vec3::new(0.0, 0.0, 0.0),
            90.0,
            1.5,
            3.0,
            "same",
        )
        .unwrap();
        let b = Portal::new(
            "same",
            "tavern",
            "village",
            Vec3::new(100.0, 0.0, 0.0),
            270.0,
            1.5,
            3.0,
            "same",
        )
        .unwrap();
        assert!(matches!(
            PortalPair::new(a, b),
            Err(PortalError::DuplicatePortalId(_))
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

    #[test]
    fn portal_pair_deserialization_and_traversal_enforce_pair_invariants() {
        let mut serialized = serde_json::to_value(doorway()).unwrap();
        serialized["a"]["link_id"] = serde_json::json!("missing-side");
        assert!(serde_json::from_value::<PortalPair>(serialized).is_err());

        // Public fields still allow callers to construct an invalid pair;
        // traversal must skip it rather than teleport to a mismatched cell.
        let mut invalid = doorway();
        invalid.b.from_cell = "unrelated-cell".to_string();
        let player = Player::new("village", Vec3::new(-1.0, 0.0, 0.0), 90.0);
        let (after, crossing) = traverse(
            &player,
            &Vec3::new(-1.0, 0.0, 0.0),
            &Vec3::new(1.0, 0.0, 0.0),
            &[invalid],
        );
        assert_eq!(after.cell, "village");
        assert_eq!(crossing, None);
    }

    #[test]
    fn traversal_with_large_finite_yaws_keeps_transform_finite() {
        let pair = PortalPair::new(
            Portal::new(
                "a",
                "village",
                "tavern",
                Vec3::new(0.0, 0.0, 0.0),
                -3.0e38,
                1.0,
                2.0,
                "b",
            )
            .unwrap(),
            Portal::new(
                "b",
                "tavern",
                "village",
                Vec3::new(10.0, 0.0, 0.0),
                3.0e38,
                1.0,
                2.0,
                "a",
            )
            .unwrap(),
        )
        .unwrap();
        let player = Player::new("village", Vec3::new(0.0, 0.0, 0.0), 0.0);
        let (after, crossing) = traverse(
            &player,
            &Vec3::new(0.0, 0.0, -1.0),
            &Vec3::new(0.0, 0.0, 1.0),
            &[pair],
        );
        assert!(crossing.is_some());
        assert!(after.yaw_deg.is_finite(), "yaw = {}", after.yaw_deg);
        assert!(
            after.position.x.is_finite()
                && after.position.y.is_finite()
                && after.position.z.is_finite(),
            "position = {:?}",
            after.position
        );
    }
}
