//! STANBEYOND Spark — hlod crate (open-world item 49)
//!
//! HLOD + impostors as pure functions over plain data. Whole
//! towns/cities collapse into cheap distant versions, swapped
//! seamlessly as the camera approaches:
//!
//! * [`HlodModel`] — per-region HLOD levels: full detail ->
//!   simplified mesh -> billboard impostor, with distance
//!   thresholds stored as data (editable in the editor UI later
//!   via dropdowns / number fields, never hard-coded here).
//! * [`generate_impostor`] — given a set of bounding volumes +
//!   a camera direction, produce an [`ImpostorDescriptor`]:
//!   billboard size, texture ref, orientation. Headless, no GPU:
//!   the descriptor is data; the renderer worker draws it.
//! * [`select_level`] / [`HlodSwapper`] — camera distance ->
//!   which level is active, with hysteresis so the level does
//!   not flicker at a boundary. Pure functions.
//! * [`transition`] / [`LevelTransition`] — the cross-fade that
//!   leads up to a switch: a blend factor in (0, 1) while the
//!   camera is inside the hysteresis band around a boundary,
//!   0 outside it and 1 where the discrete switch lands, so the
//!   two levels dissolve into each other instead of popping.
//!
//! No GPU work here: the renderer calls these per frame and
//! draws whatever level is active. See `README.md` for the seam.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// A 3-component vector (world space). Kept as `[f32; 3]` so the
/// crate has no math dependency (same convention as `lod`).
pub type Vec3 = [f32; 3];

fn sub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn length(a: Vec3) -> f32 {
    dot(a, a).sqrt()
}

fn normalize(a: Vec3) -> Vec3 {
    let scale = a[0].abs().max(a[1].abs()).max(a[2].abs());
    if scale == 0.0 {
        return [0.0, 0.0, 0.0];
    }
    let scaled = [a[0] / scale, a[1] / scale, a[2] / scale];
    let l = (scaled[0] * scaled[0] + scaled[1] * scaled[1] + scaled[2] * scaled[2]).sqrt();
    [scaled[0] / l, scaled[1] / l, scaled[2] / l]
}

fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// Errors from validating / building an HLOD model.
#[derive(Debug, Error, PartialEq)]
pub enum HlodError {
    #[error("HLOD model must have at least one level")]
    NoLevels,
    #[error("first HLOD level must start at distance 0, got {0}")]
    FirstLevelNotZero(f32),
    #[error("HLOD levels must be strictly increasing in min_distance: level {0} starts at {1}, previous at {2}")]
    LevelsNotIncreasing(usize, f32, f32),
    #[error("full-detail level must carry a mesh ref")]
    FullLevelNeedsMesh,
    #[error("simplified level {0} must carry a mesh ref")]
    SimplifiedLevelNeedsMesh(usize),
    #[error("impostor level {0} must carry a texture ref")]
    ImpostorLevelNeedsTexture(usize),
    #[error("hysteresis must be >= 0, got {0}")]
    NegativeHysteresis(f32),
    #[error("bounding sphere radius must be > 0, got {0}")]
    BadRadius(f32),
    #[error("bounding volume center must contain only finite values")]
    BadCenter,
    #[error("camera direction must be non-zero")]
    ZeroDirection,
    #[error("at least one bounding volume is required to generate an impostor")]
    NoVolumes,
    #[error("impostor descriptor values exceed the finite f32 range")]
    ImpostorOverflow,
}

// ---------------------------------------------------------------- kinds

/// What a single HLOD level draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HlodLevelKind {
    /// The real geometry, all detail.
    Full,
    /// A decimated / merged version of the same geometry.
    SimplifiedMesh,
    /// A camera-facing billboard with a pre-rendered texture.
    Impostor,
}

/// One HLOD level: applies from `min_distance` (inclusive) until
/// the next level's `min_distance`. Level 0 must start at 0.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HlodLevel {
    /// Distance (m) from the camera at which this level kicks in.
    pub min_distance: f32,
    /// What this level draws.
    pub kind: HlodLevelKind,
    /// Mesh asset ref for Full / SimplifiedMesh levels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mesh_ref: Option<String>,
    /// Triangle count of the mesh at this level (0 for impostors).
    /// Used by the profiler / draw-cost reporting, not by selection.
    #[serde(default)]
    pub triangle_count: u32,
    /// Texture asset ref for Impostor levels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub texture_ref: Option<String>,
}

impl HlodLevel {
    pub fn full(min_distance: f32, mesh_ref: impl Into<String>, triangle_count: u32) -> Self {
        Self {
            min_distance,
            kind: HlodLevelKind::Full,
            mesh_ref: Some(mesh_ref.into()),
            triangle_count,
            texture_ref: None,
        }
    }

    pub fn simplified(min_distance: f32, mesh_ref: impl Into<String>, triangle_count: u32) -> Self {
        Self {
            min_distance,
            kind: HlodLevelKind::SimplifiedMesh,
            mesh_ref: Some(mesh_ref.into()),
            triangle_count,
            texture_ref: None,
        }
    }

    pub fn impostor(min_distance: f32, texture_ref: impl Into<String>) -> Self {
        Self {
            min_distance,
            kind: HlodLevelKind::Impostor,
            mesh_ref: None,
            triangle_count: 0,
            texture_ref: Some(texture_ref.into()),
        }
    }
}

/// A bounding sphere used as input to impostor generation. A town
/// is described as a set of these (one per building / district),
/// not as raw meshes, so generation stays headless.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BoundingVolume {
    /// Sphere centre, world space.
    pub center: Vec3,
    /// Sphere radius (m). Must be > 0.
    pub radius: f32,
}

impl BoundingVolume {
    pub fn new(center: Vec3, radius: f32) -> Result<Self, HlodError> {
        if radius <= 0.0 || !radius.is_finite() {
            return Err(HlodError::BadRadius(radius));
        }
        if !center.iter().all(|v| v.is_finite()) {
            return Err(HlodError::BadCenter);
        }
        Ok(Self { center, radius })
    }
}

// ---------------------------------------------------------------- model

/// The HLOD ladder for one region (a town, a city district, a
/// landmark cluster). Levels are stored sorted by `min_distance`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HlodModel {
    /// Stable region id (matches the world-streaming region id).
    pub region_id: String,
    /// Centre of the region, world space.
    pub center: Vec3,
    /// Bounding radius of the whole region (m).
    pub radius: f32,
    /// Levels, sorted by `min_distance`, first starting at 0.
    pub levels: Vec<HlodLevel>,
    /// Hysteresis margin (m) applied at every boundary by
    /// [`select_level`]. Same value for all boundaries of this
    /// region; 0 disables hysteresis.
    #[serde(default)]
    pub hysteresis: f32,
}

#[derive(Deserialize)]
struct HlodModelRaw {
    region_id: String,
    center: Vec3,
    radius: f32,
    levels: Vec<HlodLevel>,
    #[serde(default)]
    hysteresis: f32,
}

impl<'de> Deserialize<'de> for HlodModel {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = HlodModelRaw::deserialize(deserializer)?;
        Self::new(
            raw.region_id,
            raw.center,
            raw.radius,
            raw.levels,
            raw.hysteresis,
        )
        .map_err(serde::de::Error::custom)
    }
}

impl HlodModel {
    /// Build + validate. Levels are sorted by `min_distance`
    /// first, so callers may pass them in any order.
    pub fn new(
        region_id: impl Into<String>,
        center: Vec3,
        radius: f32,
        mut levels: Vec<HlodLevel>,
        hysteresis: f32,
    ) -> Result<Self, HlodError> {
        if levels.is_empty() {
            return Err(HlodError::NoLevels);
        }
        if !center.iter().all(|value| value.is_finite()) {
            return Err(HlodError::BadCenter);
        }
        if hysteresis < 0.0 || !hysteresis.is_finite() {
            return Err(HlodError::NegativeHysteresis(hysteresis));
        }
        if radius <= 0.0 || !radius.is_finite() {
            return Err(HlodError::BadRadius(radius));
        }
        if let Some(level) = levels.iter().find(|l| !l.min_distance.is_finite()) {
            return Err(HlodError::FirstLevelNotZero(level.min_distance));
        }
        levels.sort_by(|a, b| a.min_distance.partial_cmp(&b.min_distance).unwrap());
        if levels[0].min_distance != 0.0 {
            return Err(HlodError::FirstLevelNotZero(levels[0].min_distance));
        }
        for w in levels.windows(2) {
            if w[1].min_distance <= w[0].min_distance {
                return Err(HlodError::LevelsNotIncreasing(
                    1,
                    w[1].min_distance,
                    w[0].min_distance,
                ));
            }
        }
        for (i, level) in levels.iter().enumerate() {
            match level.kind {
                HlodLevelKind::Full => {
                    if level.mesh_ref.is_none() {
                        return Err(HlodError::FullLevelNeedsMesh);
                    }
                }
                HlodLevelKind::SimplifiedMesh => {
                    if level.mesh_ref.is_none() {
                        return Err(HlodError::SimplifiedLevelNeedsMesh(i));
                    }
                }
                HlodLevelKind::Impostor => {
                    if level.texture_ref.is_none() {
                        return Err(HlodError::ImpostorLevelNeedsTexture(i));
                    }
                }
            }
        }
        Ok(Self {
            region_id: region_id.into(),
            center,
            radius,
            levels,
            hysteresis,
        })
    }

    /// Convenience: the classic three-rung ladder
    /// full (0 m) -> simplified (`simplified_at`) -> impostor
    /// (`impostor_at`), with `hysteresis` metres of margin.
    pub fn three_level(
        region_id: impl Into<String>,
        center: Vec3,
        radius: f32,
        full_mesh: impl Into<String>,
        full_tris: u32,
        simplified_at: f32,
        simplified_mesh: impl Into<String>,
        simplified_tris: u32,
        impostor_at: f32,
        impostor_texture: impl Into<String>,
        hysteresis: f32,
    ) -> Result<Self, HlodError> {
        Self::new(
            region_id,
            center,
            radius,
            vec![
                HlodLevel::full(0.0, full_mesh, full_tris),
                HlodLevel::simplified(simplified_at, simplified_mesh, simplified_tris),
                HlodLevel::impostor(impostor_at, impostor_texture),
            ],
            hysteresis,
        )
    }

    /// Distance from `camera_pos` to this region's centre.
    pub fn distance_to(&self, camera_pos: Vec3) -> f32 {
        length(sub(camera_pos, self.center))
    }

    /// The level index that applies at `distance` with NO
    /// hysteresis (pure threshold lookup). Use [`select_level`]
    /// when a current level exists and flicker matters.
    pub fn level_at(&self, distance: f32) -> usize {
        let mut idx = 0;
        for (i, level) in self.levels.iter().enumerate() {
            if distance >= level.min_distance {
                idx = i;
            } else {
                break;
            }
        }
        idx
    }
}

// ---------------------------------------------------------------- impostor

/// The headless output of impostor generation: everything the
/// renderer needs to draw one billboard, and nothing it does not.
/// No pixels are produced here — the texture is rendered by the
/// renderer worker (or baked offline) and referenced by
/// `texture_ref`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImpostorDescriptor {
    /// Region this impostor depicts.
    pub region_id: String,
    /// Texture asset holding the pre-rendered view.
    pub texture_ref: String,
    /// Billboard width (m) in world space.
    pub billboard_width: f32,
    /// Billboard height (m) in world space.
    pub billboard_height: f32,
    /// Billboard centre, world space.
    pub center: Vec3,
    /// Unit vector the billboard faces (towards the camera that
    /// the texture was rendered for).
    pub orientation: Vec3,
    /// The camera direction this impostor was generated for
    /// (unit vector, camera -> region). Re-generate when the
    /// view direction changes by more than the renderer's
    /// angular threshold; this descriptor is view-locked.
    pub view_direction: Vec3,
    /// Which atlas cell the texture lives in, if the renderer
    /// packs impostors into an atlas. `None` = standalone texture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub atlas_cell: Option<(u32, u32)>,
}

/// Generate an impostor descriptor from a set of bounding volumes
/// and a camera direction.
///
/// * The billboard centre is the centroid of the volumes,
///   weighted by radius (bigger buildings pull the centre).
/// * The billboard size is the extent of the volumes projected
///   onto the plane perpendicular to `camera_direction`:
///   width = horizontal extent, height = vertical extent, each
///   padded by the largest radius so no volume is clipped.
/// * `orientation` faces back along the camera direction, i.e.
///   the billboard normal points at the camera.
/// * Deterministic: same volumes + same direction + same
///   `texture_ref` always produce the identical descriptor
///   (bit-for-bit on the same platform; no RNG, no time, no
///   hash-map iteration order — volumes are processed in slice
///   order).
pub fn generate_impostor(
    region_id: &str,
    volumes: &[BoundingVolume],
    camera_direction: Vec3,
    texture_ref: &str,
) -> Result<ImpostorDescriptor, HlodError> {
    if volumes.is_empty() {
        return Err(HlodError::NoVolumes);
    }
    if let Some(volume) = volumes
        .iter()
        .find(|v| !v.radius.is_finite() || v.radius <= 0.0)
    {
        return Err(HlodError::BadRadius(volume.radius));
    }
    if volumes
        .iter()
        .any(|v| !v.center.iter().all(|c| c.is_finite()))
    {
        return Err(HlodError::BadCenter);
    }
    let direction_scale = camera_direction[0]
        .abs()
        .max(camera_direction[1].abs())
        .max(camera_direction[2].abs());
    if !camera_direction.iter().all(|v| v.is_finite()) || direction_scale == 0.0 {
        return Err(HlodError::ZeroDirection);
    }
    let view = normalize(camera_direction);
    // World-up based frame perpendicular to the view direction.
    // If the view is (near-)vertical, fall back to +Z as the
    // horizontal reference so the frame never degenerates.
    let up = if view[1].abs() > 0.999 {
        [0.0, 0.0, 1.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let right = normalize(cross(up, view));
    let true_up = cross(view, right);

    // Radius-weighted centroid.
    let mut total_w = 0.0f64;
    let mut weighted = [0.0f64; 3];
    for v in volumes {
        let radius = f64::from(v.radius);
        total_w += radius;
        for (axis, sum) in weighted.iter_mut().enumerate() {
            *sum += f64::from(v.center[axis]) * radius;
        }
    }
    let centroid64 = weighted.map(|sum| sum / total_w);
    let centroid = centroid64.map(|value| value as f32);
    if !centroid.iter().all(|value| value.is_finite()) {
        return Err(HlodError::ImpostorOverflow);
    }

    // Projected extents, padded by each volume's radius.
    let mut half_w = 0.0f64;
    let mut half_h = 0.0f64;
    for v in volumes {
        let rel = [
            f64::from(v.center[0]) - centroid64[0],
            f64::from(v.center[1]) - centroid64[1],
            f64::from(v.center[2]) - centroid64[2],
        ];
        let x = (rel[0] * f64::from(right[0])
            + rel[1] * f64::from(right[1])
            + rel[2] * f64::from(right[2]))
        .abs()
            + f64::from(v.radius);
        let y = (rel[0] * f64::from(true_up[0])
            + rel[1] * f64::from(true_up[1])
            + rel[2] * f64::from(true_up[2]))
        .abs()
            + f64::from(v.radius);
        if x > half_w {
            half_w = x;
        }
        if y > half_h {
            half_h = y;
        }
    }

    let billboard_width = (half_w * 2.0) as f32;
    let billboard_height = (half_h * 2.0) as f32;
    if !billboard_width.is_finite() || !billboard_height.is_finite() {
        return Err(HlodError::ImpostorOverflow);
    }
    Ok(ImpostorDescriptor {
        region_id: region_id.to_string(),
        texture_ref: texture_ref.to_string(),
        billboard_width,
        billboard_height,
        center: centroid,
        orientation: [-view[0], -view[1], -view[2]],
        view_direction: view,
        atlas_cell: None,
    })
}

// ---------------------------------------------------------------- swap

/// A cross-fade between two HLOD levels: the renderer draws `from`
/// with weight `1 - blend` and `to` with weight `blend` (alpha fade,
/// or dithered by `blend` for opaque geometry). `blend` is 0 outside
/// a transition band (fully `from`), 1 once the switch is complete
/// (fully `to`), and strictly between 0 and 1 inside the band — so a
/// camera moving through the hysteresis margin sees the two levels
/// dissolve into each other instead of a hard pop.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LevelTransition {
    /// Level the camera is leaving.
    pub from: usize,
    /// Level the camera is moving toward.
    pub to: usize,
    /// Weight of `to` (0.0 = fully `from`, 1.0 = fully `to`).
    pub blend: f32,
}

/// Pick the active level index for `distance`, given the
/// currently active level (`None` on first frame) and the
/// model's hysteresis margin.
///
/// Rule: moving to a *cheaper* (higher-index) level requires
/// crossing its threshold by the full hysteresis margin;
/// moving back to a *richer* (lower-index) level requires
/// dropping below its threshold by the same margin. Inside the
/// margin band the current level stays, so a camera hovering
/// at a boundary — or jittering a few metres — never
/// flip-flops. Pure function: no state, no time.
///
/// The discrete switch this returns is the *end* of a transition:
/// use [`transition`] for the cross-fade that leads up to it — the
/// blend ramps 0 -> 1 across the same hysteresis band and reaches 1
/// exactly where this function switches.
pub fn select_level(model: &HlodModel, distance: f32, current: Option<usize>) -> usize {
    let target = model.level_at(distance);
    let Some(cur) = current else {
        return target;
    };
    if cur >= model.levels.len() {
        return target;
    }
    if target == cur {
        return cur;
    }
    let h = model.hysteresis;
    if target > cur {
        // Going cheaper: must be past the target threshold + h.
        let threshold = model.levels[target].min_distance + h;
        if distance >= threshold {
            target
        } else {
            cur
        }
    } else {
        // Going richer: must be below the current level's
        // threshold - h (i.e. back inside the richer band).
        let threshold = model.levels[cur].min_distance - h;
        if distance < threshold {
            target
        } else {
            cur
        }
    }
}

/// Cross-fade transition for `distance`, given the currently active
/// level (`None` on first frame).
///
/// The transition band is the hysteresis band around a boundary:
/// for a boundary at threshold `T` with hysteresis `h`, the band is
/// `[T - h, T + h]`. Inside the band, `blend` is the camera's
/// progress through it — 0 at the edge nearest the current level,
/// 1 at the edge where [`select_level`] switches. Outside every
/// band the transition is `from == to == current` with `blend` 0
/// (nothing is fading). With zero hysteresis the band has zero
/// width, so the blend is a step: 0 or 1.
///
/// When the plain threshold lookup already disagrees with the
/// current level (the camera is past the threshold but hysteresis
/// is still holding the old level), the transition runs between
/// the two levels with the blend from the same band formula. When
/// they agree, the transition runs toward the *nearest* boundary
/// the camera is inside the band of, so the fade starts before
/// the threshold is even reached. Pure function: no state, no time.
pub fn transition(
    model: &HlodModel,
    distance: f32,
    current: Option<usize>,
) -> LevelTransition {
    let target = model.level_at(distance);
    let Some(cur) = current else {
        return LevelTransition {
            from: target,
            to: target,
            blend: 0.0,
        };
    };
    let cur = cur.min(model.levels.len() - 1);
    let h = model.hysteresis;
    // Progress through the band [T - h, T + h] in the direction of
    // travel: 0 at the near edge, 1 at the far edge (the switch point).
    let band_blend = |threshold: f32, outgoing: bool| -> f32 {
        if h <= 0.0 {
            return 1.0;
        }
        let t = if outgoing {
            (distance - (threshold - h)) / (2.0 * h)
        } else {
            ((threshold + h) - distance) / (2.0 * h)
        };
        t.clamp(0.0, 1.0)
    };
    if target != cur {
        let boundary = cur.max(target);
        let threshold = model.levels[boundary].min_distance;
        return LevelTransition {
            from: cur,
            to: target,
            blend: band_blend(threshold, target > cur),
        };
    }
    if h > 0.0 {
        // Nearest boundary whose band we are inside, if any.
        let mut best: Option<(f32, usize, bool)> = None; // (|d - T|, to, outgoing)
        if cur + 1 < model.levels.len() {
            let threshold = model.levels[cur + 1].min_distance;
            if distance >= threshold - h {
                best = Some(((distance - threshold).abs(), cur + 1, true));
            }
        }
        if cur > 0 {
            let threshold = model.levels[cur].min_distance;
            if distance <= threshold + h {
                let candidate = ((distance - threshold).abs(), cur - 1, false);
                if best.is_none_or(|(best_d, _, _)| candidate.0 < best_d) {
                    best = Some(candidate);
                }
            }
        }
        if let Some((_, to, outgoing)) = best {
            let threshold = model.levels[to.max(cur)].min_distance;
            let blend = band_blend(threshold, outgoing);
            if blend > 0.0 {
                return LevelTransition {
                    from: cur,
                    to,
                    blend,
                };
            }
        }
    }
    LevelTransition {
        from: cur,
        to: cur,
        blend: 0.0,
    }
}

/// Stateful wrapper around [`select_level`]: keeps the current
/// level per region so the renderer can call one method per
/// frame. The swap decision itself stays in the pure function.
#[derive(Debug, Clone)]
pub struct HlodSwapper {
    model: HlodModel,
    current: Option<usize>,
}

impl HlodSwapper {
    pub fn new(model: HlodModel) -> Self {
        Self {
            model,
            current: None,
        }
    }

    /// Feed the camera distance for this frame; returns the
    /// active level index (and its kind via [`HlodSwapper::level`]).
    pub fn update(&mut self, distance: f32) -> usize {
        let next = select_level(&self.model, distance, self.current);
        self.current = Some(next);
        next
    }

    /// Feed the camera distance for this frame; returns the
    /// cross-fade transition in progress (see [`transition`]).
    /// The discrete level still updates exactly as
    /// [`HlodSwapper::update`] does — the transition describes the
    /// blend for *this* frame, and its `blend` is 1 on the frame
    /// the switch lands.
    pub fn transition(&mut self, distance: f32) -> LevelTransition {
        let t = transition(&self.model, distance, self.current);
        self.current = Some(select_level(&self.model, distance, self.current));
        t
    }

    /// Convenience: feed a camera position instead of a distance.
    pub fn update_for_camera(&mut self, camera_pos: Vec3) -> usize {
        self.update(self.model.distance_to(camera_pos))
    }

    pub fn current(&self) -> Option<usize> {
        self.current
    }

    pub fn level(&self) -> Option<&HlodLevel> {
        self.current.and_then(|i| self.model.levels.get(i))
    }

    pub fn model(&self) -> &HlodModel {
        &self.model
    }
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    fn town() -> HlodModel {
        HlodModel::three_level(
            "old-town",
            [0.0, 0.0, 0.0],
            120.0,
            "town_full.glb",
            480_000,
            150.0,
            "town_simple.glb",
            24_000,
            400.0,
            "town_impostor.png",
            10.0,
        )
        .unwrap()
    }

    #[test]
    fn level_switches_at_the_right_distances() {
        let m = town();
        assert_eq!(m.level_at(0.0), 0);
        assert_eq!(m.level_at(149.9), 0);
        assert_eq!(m.level_at(150.0), 1);
        assert_eq!(m.level_at(399.9), 1);
        assert_eq!(m.level_at(400.0), 2);
        assert_eq!(m.level_at(10_000.0), 2);
        assert_eq!(m.levels[0].kind, HlodLevelKind::Full);
        assert_eq!(m.levels[1].kind, HlodLevelKind::SimplifiedMesh);
        assert_eq!(m.levels[2].kind, HlodLevelKind::Impostor);
    }

    #[test]
    fn hysteresis_prevents_flip_flopping_on_approach_then_retreat() {
        let m = town();
        // Approach: at 155 m the plain threshold says level 1, but
        // hysteresis (150 + 10) has not been crossed yet.
        let mut s = HlodSwapper::new(m);
        assert_eq!(s.update(100.0), 0);
        assert_eq!(s.update(155.0), 0, "inside hysteresis band: stays full");
        assert_eq!(s.update(160.0), 1, "past 150 + 10: switches to simplified");
        // Retreat slightly: 155 m is back below the switch point,
        // but above 150 - 10, so the level must stay.
        assert_eq!(s.update(155.0), 1, "retreat inside band: stays simplified");
        assert_eq!(s.update(145.0), 1, "still inside band (150 - 10 = 140)");
        assert_eq!(s.update(139.0), 0, "below 150 - 10: back to full");
    }

    #[test]
    fn cross_fade_blends_inside_the_hysteresis_band() {
        let m = town(); // boundaries at 150 / 400 m, hysteresis 10 m.
        // Approaching the simplified boundary from full detail: the
        // blend ramps 0 -> 1 across [140, 160].
        let t = transition(&m, 140.0, Some(0));
        assert_eq!(
            (t.from, t.to, t.blend),
            (0, 0, 0.0),
            "at the band edge nothing is fading yet"
        );
        let t = transition(&m, 145.0, Some(0));
        assert_eq!((t.from, t.to), (0, 1));
        assert!((t.blend - 0.25).abs() < 1e-6, "blend = {}", t.blend);
        let t = transition(&m, 150.0, Some(0));
        assert!((t.blend - 0.5).abs() < 1e-6, "blend = {}", t.blend);
        let t = transition(&m, 155.0, Some(0));
        assert!((t.blend - 0.75).abs() < 1e-6, "blend = {}", t.blend);
        // At the far band edge the blend is complete — and that is
        // exactly where select_level switches.
        let t = transition(&m, 160.0, Some(0));
        assert_eq!((t.from, t.to, t.blend), (0, 1, 1.0));
        assert_eq!(select_level(&m, 160.0, Some(0)), 1);
        // Outside every band: no transition, blend 0.
        assert_eq!(
            transition(&m, 100.0, Some(0)),
            LevelTransition {
                from: 0,
                to: 0,
                blend: 0.0
            }
        );
        assert_eq!(
            transition(&m, 500.0, Some(2)),
            LevelTransition {
                from: 2,
                to: 2,
                blend: 0.0
            }
        );
        // Retreat: current simplified, approaching the full boundary.
        // The blend is the weight of the richer level, so it runs
        // 0 -> 1 as the camera closes from 160 m to 140 m.
        let t = transition(&m, 155.0, Some(1));
        assert_eq!((t.from, t.to), (1, 0));
        assert!((t.blend - 0.25).abs() < 1e-6, "blend = {}", t.blend);
        let t = transition(&m, 145.0, Some(1));
        assert!((t.blend - 0.75).abs() < 1e-6, "blend = {}", t.blend);
        let t = transition(&m, 140.0, Some(1));
        assert_eq!((t.from, t.to, t.blend), (1, 0, 1.0));
        // No current level yet: no blend, fully the threshold level.
        assert_eq!(
            transition(&m, 155.0, None),
            LevelTransition {
                from: 1,
                to: 1,
                blend: 0.0
            }
        );
        // Zero hysteresis: the blend is a step, 0 or 1.
        let mut no_h = town();
        no_h.hysteresis = 0.0;
        assert_eq!(transition(&no_h, 155.0, Some(0)).blend, 1.0);
        assert_eq!(transition(&no_h, 149.0, Some(0)).blend, 0.0);
    }

    #[test]
    fn swapper_transition_reports_the_blend_per_frame() {
        let m = town();
        let mut s = HlodSwapper::new(m);
        assert_eq!(
            s.transition(100.0),
            LevelTransition {
                from: 0,
                to: 0,
                blend: 0.0
            }
        );
        assert_eq!(s.current(), Some(0));
        let t = s.transition(155.0);
        assert_eq!((t.from, t.to), (0, 1));
        assert!((t.blend - 0.75).abs() < 1e-6, "blend = {}", t.blend);
        assert_eq!(
            s.current(),
            Some(0),
            "still full: the discrete switch waits for the band edge"
        );
        let t = s.transition(160.0);
        assert_eq!(t.blend, 1.0);
        assert_eq!(s.current(), Some(1), "blend complete: switched");
    }

    #[test]
    fn hysteresis_prevents_flip_flopping_at_the_impostor_boundary() {
        let m = town();
        let mut s = HlodSwapper::new(m);
        assert_eq!(s.update(500.0), 2);
        assert_eq!(s.update(395.0), 2, "inside band: stays impostor");
        assert_eq!(s.update(389.0), 1, "below 400 - 10: back to simplified");
        assert_eq!(
            s.update(405.0),
            1,
            "re-approach inside band: stays simplified"
        );
        assert_eq!(s.update(410.0), 2, "past 400 + 10: impostor again");
    }

    #[test]
    fn select_level_is_a_pure_function_of_its_inputs() {
        let m = town();
        // Same inputs, same answer, twice — no hidden state.
        for _ in 0..3 {
            assert_eq!(select_level(&m, 155.0, Some(0)), 0);
            assert_eq!(select_level(&m, 160.0, Some(0)), 1);
            assert_eq!(select_level(&m, 155.0, Some(1)), 1);
        }
        // No current level yet: plain threshold answer.
        assert_eq!(select_level(&m, 155.0, None), 1);
        // Zero hysteresis behaves like the plain threshold lookup.
        let mut no_h = town();
        no_h.hysteresis = 0.0;
        assert_eq!(select_level(&no_h, 150.0, Some(0)), 1);
        assert_eq!(select_level(&no_h, 149.9, Some(1)), 0);
    }

    #[test]
    fn impostor_descriptor_is_deterministic() {
        let vols = [
            BoundingVolume::new([0.0, 10.0, 0.0], 15.0).unwrap(),
            BoundingVolume::new([30.0, 5.0, 10.0], 8.0).unwrap(),
            BoundingVolume::new([-20.0, 12.0, -5.0], 12.0).unwrap(),
        ];
        let dir = [1.0, 0.0, 1.0];
        let a = generate_impostor("old-town", &vols, dir, "town_impostor.png").unwrap();
        let b = generate_impostor("old-town", &vols, dir, "town_impostor.png").unwrap();
        assert_eq!(a, b, "same inputs must give the identical descriptor");
        // Orientation faces the camera: opposite the view direction.
        assert!((a.orientation[0] + 0.70710677).abs() < 1e-5);
        assert!(a.orientation[1].abs() < 1e-5);
        assert!((a.orientation[2] + 0.70710677).abs() < 1e-5);
        // Billboard is big enough to cover the town: the diagonal
        // view foreshortens the 50 m x-span, so the projected
        // width is ~45 m (not the full 50 + radii); the height
        // covers the tallest building plus its radius.
        assert!(a.billboard_width >= 44.0);
        assert!(a.billboard_height > 0.0);
        assert_eq!(a.texture_ref, "town_impostor.png");
        assert_eq!(a.region_id, "old-town");
    }

    #[test]
    fn impostor_changes_with_view_direction_but_not_with_volume_order_effects() {
        let vols = [
            BoundingVolume::new([0.0, 10.0, 0.0], 15.0).unwrap(),
            BoundingVolume::new([30.0, 5.0, 10.0], 8.0).unwrap(),
        ];
        let from_east = generate_impostor("r", &vols, [1.0, 0.0, 0.0], "t.png").unwrap();
        let from_north = generate_impostor("r", &vols, [0.0, 0.0, 1.0], "t.png").unwrap();
        assert_ne!(
            from_east.orientation, from_north.orientation,
            "different view direction must give a different facing"
        );
        // A single volume's billboard is exactly its diameter in
        // both axes (radius padding, no other volumes to extend it).
        let single = generate_impostor(
            "r",
            &[BoundingVolume::new([0.0, 0.0, 0.0], 5.0).unwrap()],
            [0.0, 0.0, 1.0],
            "t.png",
        )
        .unwrap();
        assert!((single.billboard_width - 10.0).abs() < 1e-5);
        assert!((single.billboard_height - 10.0).abs() < 1e-5);
    }

    #[test]
    fn impostor_rejects_bad_inputs() {
        let vols = [BoundingVolume::new([0.0, 0.0, 0.0], 5.0).unwrap()];
        assert_eq!(
            generate_impostor("r", &[], [1.0, 0.0, 0.0], "t.png"),
            Err(HlodError::NoVolumes)
        );
        assert_eq!(
            generate_impostor("r", &vols, [0.0, 0.0, 0.0], "t.png"),
            Err(HlodError::ZeroDirection)
        );
        assert_eq!(
            BoundingVolume::new([0.0, 0.0, 0.0], 0.0),
            Err(HlodError::BadRadius(0.0))
        );
    }

    #[test]
    fn impostor_normalizes_large_finite_view_direction() {
        let volume = [BoundingVolume::new([0.0; 3], 2.0).unwrap()];
        let descriptor =
            generate_impostor("r", &volume, [f32::MAX, f32::MAX, 0.0], "t.png").unwrap();
        assert!(descriptor
            .view_direction
            .iter()
            .all(|value| value.is_finite()));
        assert!((descriptor.view_direction[0] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
        assert!((descriptor.view_direction[1] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
        assert!(descriptor.orientation.iter().all(|value| value.is_finite()));
        assert!(descriptor.billboard_width.is_finite() && descriptor.billboard_width > 0.0);
        assert!(descriptor.billboard_height.is_finite() && descriptor.billboard_height > 0.0);
    }

    #[test]
    fn impostor_accepts_tiny_nonzero_view_direction() {
        let volume = [BoundingVolume::new([0.0; 3], 2.0).unwrap()];
        let descriptor = generate_impostor("r", &volume, [1e-10, 0.0, 0.0], "t.png").unwrap();
        assert_eq!(descriptor.view_direction, [1.0, 0.0, 0.0]);
    }

    #[test]
    fn impostor_rejects_exact_zero_view_direction() {
        let volume = [BoundingVolume::new([0.0; 3], 2.0).unwrap()];
        assert_eq!(
            generate_impostor("r", &volume, [0.0, 0.0, 0.0], "t.png"),
            Err(HlodError::ZeroDirection)
        );
    }

    #[test]
    fn impostor_weighted_centroid_does_not_overflow_for_finite_inputs() {
        let volume = [BoundingVolume::new([f32::MAX, 0.0, 0.0], 2.0).unwrap()];
        let descriptor = generate_impostor("r", &volume, [1.0, 0.0, 0.0], "t.png").unwrap();
        assert_eq!(descriptor.center, [f32::MAX, 0.0, 0.0]);
        assert!(descriptor.center.iter().all(|value| value.is_finite()));
        assert!(descriptor.billboard_width.is_finite() && descriptor.billboard_width > 0.0);
        assert!(descriptor.billboard_height.is_finite() && descriptor.billboard_height > 0.0);
    }

    #[test]
    fn model_validation_rejects_bad_ladders() {
        assert_eq!(
            HlodModel::new("r", [0.0; 3], 10.0, vec![], 5.0),
            Err(HlodError::NoLevels)
        );
        // First level must start at 0.
        assert_eq!(
            HlodModel::new(
                "r",
                [0.0; 3],
                10.0,
                vec![HlodLevel::full(10.0, "m.glb", 100)],
                5.0
            ),
            Err(HlodError::FirstLevelNotZero(10.0))
        );
        // Duplicate thresholds are not a ladder.
        assert_eq!(
            HlodModel::new(
                "r",
                [0.0; 3],
                10.0,
                vec![
                    HlodLevel::full(0.0, "a.glb", 100),
                    HlodLevel::simplified(0.0, "b.glb", 10),
                ],
                5.0
            ),
            Err(HlodError::LevelsNotIncreasing(1, 0.0, 0.0))
        );
        // Full level without a mesh, impostor without a texture.
        assert_eq!(
            HlodModel::new(
                "r",
                [0.0; 3],
                10.0,
                vec![HlodLevel {
                    min_distance: 0.0,
                    kind: HlodLevelKind::Full,
                    mesh_ref: None,
                    triangle_count: 0,
                    texture_ref: None,
                }],
                5.0
            ),
            Err(HlodError::FullLevelNeedsMesh)
        );
        assert_eq!(
            HlodModel::new(
                "r",
                [0.0; 3],
                10.0,
                vec![
                    HlodLevel::full(0.0, "a.glb", 100),
                    HlodLevel {
                        min_distance: 100.0,
                        kind: HlodLevelKind::Impostor,
                        mesh_ref: None,
                        triangle_count: 0,
                        texture_ref: None,
                    },
                ],
                5.0
            ),
            Err(HlodError::ImpostorLevelNeedsTexture(1))
        );
        // Negative hysteresis is rejected; levels given out of
        // order are sorted, not rejected.
        assert_eq!(
            HlodModel::three_level(
                "r", [0.0; 3], 10.0, "a.glb", 100, 50.0, "b.glb", 10, 100.0, "t.png", -1.0
            ),
            Err(HlodError::NegativeHysteresis(-1.0))
        );
        let sorted = HlodModel::new(
            "r",
            [0.0; 3],
            10.0,
            vec![
                HlodLevel::impostor(400.0, "t.png"),
                HlodLevel::full(0.0, "a.glb", 100),
            ],
            0.0,
        )
        .unwrap();
        assert_eq!(sorted.levels[0].kind, HlodLevelKind::Full);
        assert_eq!(sorted.levels[1].kind, HlodLevelKind::Impostor);
    }

    #[test]
    fn serde_round_trips() {
        let m = town();
        let json = serde_json::to_string(&m).unwrap();
        let back: HlodModel = serde_json::from_str(&json).unwrap();
        assert_eq!(m, back);
        let vols = [BoundingVolume::new([1.0, 2.0, 3.0], 4.0).unwrap()];
        let d = generate_impostor("r", &vols, [0.0, 0.0, 1.0], "t.png").unwrap();
        let json = serde_json::to_string(&d).unwrap();
        let back: ImpostorDescriptor = serde_json::from_str(&json).unwrap();
        assert_eq!(d, back);
    }

    #[test]
    fn swapper_tracks_distance_from_camera_position() {
        let m = town();
        let mut s = HlodSwapper::new(m);
        // Camera 100 m from the centre: full detail.
        assert_eq!(s.update_for_camera([100.0, 0.0, 0.0]), 0);
        assert_eq!(s.level().unwrap().kind, HlodLevelKind::Full);
        // Camera 500 m away: impostor.
        assert_eq!(s.update_for_camera([500.0, 0.0, 0.0]), 2);
        assert_eq!(s.level().unwrap().kind, HlodLevelKind::Impostor);
        assert_eq!(s.current(), Some(2));
    }

    #[test]
    fn triangle_counts_fall_with_distance() {
        // The whole point of the ladder: cheaper the further away.
        let m = town();
        let mut prev = u32::MAX;
        for d in [0.0, 200.0, 500.0] {
            let tris = m.levels[m.level_at(d)].triangle_count;
            assert!(tris <= prev, "tris must not rise with distance");
            prev = tris;
        }
        assert_eq!(m.levels[0].triangle_count, 480_000);
        assert_eq!(m.levels[2].triangle_count, 0, "impostor draws 2 triangles");
    }

    #[test]
    fn rejects_nonfinite_threshold_and_bounding_centers() {
        assert!(matches!(
            HlodModel::new(
                "r",
                [f32::NAN, 0.0, 0.0],
                1.0,
                vec![HlodLevel::full(0.0, "m", 1)],
                0.0
            ),
            Err(HlodError::BadCenter)
        ));
        assert!(HlodModel::new(
            "r",
            [0.0; 3],
            1.0,
            vec![HlodLevel::full(f32::NAN, "m", 1)],
            0.0
        )
        .is_err());
        assert!(matches!(
            BoundingVolume::new([f32::INFINITY, 0.0, 0.0], 1.0),
            Err(HlodError::BadCenter)
        ));
        let malformed = [BoundingVolume {
            center: [f32::NAN, 0.0, 0.0],
            radius: 1.0,
        }];
        assert!(matches!(
            generate_impostor("r", &malformed, [0.0, 0.0, 1.0], "t"),
            Err(HlodError::BadCenter)
        ));
    }
}

#[cfg(test)]
mod audit_regressions {
    use super::*;

    #[test]
    fn deserialize_rejects_model_that_constructor_would_reject() {
        let model = HlodModel::new(
            "region",
            [0.0; 3],
            10.0,
            vec![HlodLevel::full(0.0, "full.glb", 100)],
            0.0,
        )
        .unwrap();
        let mut value = serde_json::to_value(model).unwrap();
        value["radius"] = serde_json::json!(-1.0);
        assert!(serde_json::from_value::<HlodModel>(value).is_err());
    }

    #[test]
    fn impostor_reports_bad_radius_for_malformed_public_volume() {
        let volume = [BoundingVolume {
            center: [0.0; 3],
            radius: 0.0,
        }];
        assert_eq!(
            generate_impostor("r", &volume, [0.0, 0.0, 1.0], "t"),
            Err(HlodError::BadRadius(0.0))
        );
    }
}
