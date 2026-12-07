//! STANBEYOND Spark — lod crate (launch-competitiveness item 29)
//!
//! Auto-LOD + occlusion culling as pure functions over plain data:
//!
//! * [`LodModel`] — per-model LOD levels (distance threshold +
//!   simplified mesh ref + triangle count); [`select_lod`] picks the
//!   level for a camera distance.
//! * [`Frustum`] — six planes built from a camera
//!   ([`frustum_from_camera`]); [`sphere_in_frustum`] /
//!   [`aabb_in_frustum`] return visible/hidden per object.
//! * [`is_occluded`] — a bounding-sphere occluder test: an object
//!   fully hidden behind a nearer occluder sphere (as seen from the
//!   camera) is culled; a partially visible one is kept.
//!
//! No GPU work here: the renderer calls these per frame and skips
//! drawing culled / simplified objects. See `README.md` for the seam.

use serde::{Deserialize, Serialize};

/// A 3-component vector (world space). Kept as `[f32; 3]` so the
/// crate has no math dependency.
pub type Vec3 = [f32; 3];

fn sub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn length(a: Vec3) -> f32 {
    a[0].hypot(a[1]).hypot(a[2])
}

fn normalize(a: Vec3) -> Vec3 {
    let l = length(a);
    if l < 1e-9 {
        [0.0, 0.0, 0.0]
    } else {
        [a[0] / l, a[1] / l, a[2] / l]
    }
}

// ---------------------------------------------------------------- LOD

/// One LOD level: applies from `min_distance` (inclusive) until the
/// next level's `min_distance`. Level 0 must start at 0.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LodLevel {
    /// Distance (m) from the camera at which this level kicks in.
    pub min_distance: f32,
    /// Mesh asset this level draws (e.g. `"tree_high.glb"`).
    pub mesh_ref: String,
    /// Triangle count of the simplified mesh (for the profiler).
    pub triangle_count: u32,
}

/// Per-model LOD set. Levels are kept sorted by `min_distance`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "LodModelRaw")]
pub struct LodModel {
    pub model_id: String,
    pub levels: Vec<LodLevel>,
}

#[derive(Deserialize)]
struct LodModelRaw {
    model_id: String,
    levels: Vec<LodLevel>,
}

impl TryFrom<LodModelRaw> for LodModel {
    type Error = String;

    fn try_from(raw: LodModelRaw) -> Result<Self, Self::Error> {
        Self::new(raw.model_id, raw.levels)
            .ok_or_else(|| "LOD model has invalid or duplicate distance thresholds".to_string())
    }
}

impl LodModel {
    /// Build from levels (sorted by distance; at least one level,
    /// first starting at 0). Returns `None` on an empty list or when
    /// any `min_distance` is non-finite.
    pub fn new(model_id: impl Into<String>, mut levels: Vec<LodLevel>) -> Option<Self> {
        if levels.is_empty()
            || levels
                .iter()
                .any(|level| !level.min_distance.is_finite() || level.min_distance < 0.0)
        {
            return None;
        }
        levels.sort_by(|a, b| {
            a.min_distance
                .partial_cmp(&b.min_distance)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        if levels
            .windows(2)
            .any(|pair| pair[0].min_distance == pair[1].min_distance)
        {
            return None;
        }
        if levels[0].min_distance > 0.0 {
            levels.insert(
                0,
                LodLevel {
                    min_distance: 0.0,
                    mesh_ref: levels[0].mesh_ref.clone(),
                    triangle_count: levels[0].triangle_count,
                },
            );
        }
        Some(Self {
            model_id: model_id.into(),
            levels,
        })
    }

    /// Pick the level for a camera distance (pure function).
    pub fn select(&self, distance: f32) -> Option<&LodLevel> {
        select_lod(&self.levels, distance)
    }

    /// Triangle count the renderer would draw at this distance.
    pub fn triangles_at(&self, distance: f32) -> Option<u32> {
        self.select(distance).map(|level| level.triangle_count)
    }
}

/// Pure LOD selection: the last level whose `min_distance` is <=
/// `distance`. Works even when levels are not sorted by `min_distance`.
pub fn select_lod(levels: &[LodLevel], distance: f32) -> Option<&LodLevel> {
    // Public fields and direct callers can bypass `LodModel::new` and
    // deserialization validation; fail closed rather than silently making
    // one of two same-distance levels unreachable.
    if levels.iter().enumerate().any(|(index, level)| {
        level.min_distance.is_finite()
            && levels[..index]
                .iter()
                .any(|previous| previous.min_distance == level.min_distance)
    }) {
        return None;
    }
    let mut chosen = None;
    for level in levels {
        if distance >= level.min_distance {
            if chosen
                .map(|current: &LodLevel| level.min_distance >= current.min_distance)
                .unwrap_or(true)
            {
                chosen = Some(level);
            }
        }
    }
    chosen.or_else(|| {
        levels
            .iter()
            .filter(|level| level.min_distance.is_finite())
            .min_by(|a, b| {
                a.min_distance
                    .partial_cmp(&b.min_distance)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    })
}

/// Dropdown-friendly LOD presets for the editor (distances in metres).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LodPreset {
    /// Near / mid / far at 15 m / 40 m.
    Standard,
    /// Aggressive: 8 m / 20 m / 50 m (low-end / Android).
    Aggressive,
    /// Only one switch, at 60 m.
    Gentle,
    /// No simplification (single full-detail level).
    Off,
}

impl LodPreset {
    /// Level thresholds (excluding the implicit level-0 at 0 m).
    pub fn thresholds(self) -> &'static [f32] {
        match self {
            LodPreset::Standard => &[15.0, 40.0],
            LodPreset::Aggressive => &[8.0, 20.0, 50.0],
            LodPreset::Gentle => &[60.0],
            LodPreset::Off => &[],
        }
    }

    pub fn dropdown_options() -> &'static [&'static str] {
        &["Standard", "Aggressive", "Gentle", "Off"]
    }
}

// ------------------------------------------------------------- frustum

/// A plane: points with `dot(normal, p) + d >= 0` are on the inside.
/// All frustum planes point inward.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Plane {
    pub normal: Vec3,
    pub d: f32,
}

impl Plane {
    fn from_points(a: Vec3, b: Vec3, c: Vec3, inside: Vec3) -> Plane {
        // Normal from the winding; flip so `inside` is on the + side.
        let n = normalize(cross(sub(b, a), sub(c, a)));
        let d = -dot(n, a);
        if dot(n, inside) + d < 0.0 {
            Plane {
                normal: [-n[0], -n[1], -n[2]],
                d: -d,
            }
        } else {
            Plane { normal: n, d }
        }
    }

    fn distance(&self, p: Vec3) -> f32 {
        dot(self.normal, p) + self.d
    }
}

/// A view frustum: six inward-facing planes in order
/// [near, far, left, right, top, bottom].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Frustum {
    pub planes: [Plane; 6],
}

/// Build a frustum from a camera. `forward` and `up` need not be
/// normalised; they must not be parallel. Angles in radians,
/// `fov_y` is the vertical field of view.
pub fn frustum_from_camera(
    position: Vec3,
    forward: Vec3,
    up: Vec3,
    fov_y: f32,
    aspect: f32,
    near: f32,
    far: f32,
) -> Frustum {
    let f = normalize(forward);
    let r = normalize(cross(f, normalize(up)));
    let u = cross(r, f);
    let tan_half = (fov_y / 2.0).tan();
    let near_h = near * tan_half;
    let near_w = near_h * aspect;
    let far_h = far * tan_half;
    let far_w = far_h * aspect;
    let nc = [
        position[0] + f[0] * near,
        position[1] + f[1] * near,
        position[2] + f[2] * near,
    ];
    let fc = [
        position[0] + f[0] * far,
        position[1] + f[1] * far,
        position[2] + f[2] * far,
    ];
    let add = |c: Vec3, a: Vec3, s: f32, b: Vec3, t: f32| -> Vec3 {
        [
            c[0] + a[0] * s + b[0] * t,
            c[1] + a[1] * s + b[1] * t,
            c[2] + a[2] * s + b[2] * t,
        ]
    };
    // Near-plane corners.
    let ntl = add(nc, u, near_h, r, -near_w);
    let ntr = add(nc, u, near_h, r, near_w);
    let nbl = add(nc, u, -near_h, r, -near_w);
    let nbr = add(nc, u, -near_h, r, near_w);
    // Far-plane corners.
    let ftl = add(fc, u, far_h, r, -far_w);
    let ftr = add(fc, u, far_h, r, far_w);
    let fbl = add(fc, u, -far_h, r, -far_w);
    let fbr = add(fc, u, -far_h, r, far_w);
    // A point safely inside the frustum (midway along the view axis).
    let inside = [
        position[0] + f[0] * (near + far) / 2.0,
        position[1] + f[1] * (near + far) / 2.0,
        position[2] + f[2] * (near + far) / 2.0,
    ];
    Frustum {
        planes: [
            Plane::from_points(ntr, ntl, nbl, inside), // near
            Plane::from_points(ftl, ftr, fbr, inside), // far
            Plane::from_points(nbl, ntl, ftl, inside), // left
            Plane::from_points(ntr, nbr, fbr, inside), // right
            Plane::from_points(ntl, ntr, ftr, inside), // top
            Plane::from_points(nbr, nbl, fbl, inside), // bottom
        ],
    }
}

/// True when a bounding sphere is at least partly inside the frustum.
/// A sphere fully outside any one plane is hidden.
pub fn sphere_in_frustum(frustum: &Frustum, center: Vec3, radius: f32) -> bool {
    frustum.planes.iter().all(|p| p.distance(center) >= -radius)
}

/// True when an axis-aligned bounding box is at least partly inside
/// the frustum (tests the box corner furthest inside each plane).
pub fn aabb_in_frustum(frustum: &Frustum, min: Vec3, max: Vec3) -> bool {
    for plane in &frustum.planes {
        // Furthest-inside corner: pick max coord where normal is
        // positive, min where negative.
        let corner: Vec3 = [
            if plane.normal[0] >= 0.0 {
                max[0]
            } else {
                min[0]
            },
            if plane.normal[1] >= 0.0 {
                max[1]
            } else {
                min[1]
            },
            if plane.normal[2] >= 0.0 {
                max[2]
            } else {
                min[2]
            },
        ];
        if plane.distance(corner) < 0.0 {
            return false;
        }
    }
    true
}

// ------------------------------------------------------------ occluders

/// A bounding-sphere occluder (e.g. a building or hill the renderer
/// knows hides things behind it). The renderer picks occluders from
/// large static objects; this crate only tests against them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Occluder {
    pub center: Vec3,
    pub radius: f32,
}

/// True when the object sphere is FULLY hidden behind the occluder
/// sphere as seen from `camera`. Test: the occluder must be closer
/// than the object, and the object's angular disc (as seen from the
/// camera) must lie entirely inside the occluder's angular disc.
/// A partially visible object returns false (kept, never wrongly
/// culled). Degenerate cases (camera inside the occluder, object
/// closer than the occluder) return false.
pub fn is_occluded(
    camera: Vec3,
    object_center: Vec3,
    object_radius: f32,
    occluder: &Occluder,
) -> bool {
    let to_obj = sub(object_center, camera);
    let to_occ = sub(occluder.center, camera);
    let d_obj = length(to_obj);
    let d_occ = length(to_occ);
    if d_obj < 1e-6 || d_occ < 1e-6 || d_occ >= d_obj {
        return false; // occluder not in front of the object
    }
    if occluder.radius >= d_occ {
        return false; // camera inside (or on) the occluder: no culling
    }
    if object_radius >= d_obj {
        return false; // camera inside the object: keep it
    }
    // Angular radii (small-angle-safe via asin of radius/distance).
    let occ_ang = (occluder.radius / d_occ).clamp(-1.0, 1.0).asin();
    let obj_ang = (object_radius / d_obj).clamp(-1.0, 1.0).asin();
    // Angle between the two directions.
    let cos_sep = dot(
        [to_obj[0] / d_obj, to_obj[1] / d_obj, to_obj[2] / d_obj],
        [to_occ[0] / d_occ, to_occ[1] / d_occ, to_occ[2] / d_occ],
    )
    .clamp(-1.0, 1.0);
    let sep = cos_sep.acos();
    // Fully inside iff separation + object angular radius <=
    // occluder angular radius.
    sep + obj_ang <= occ_ang
}

/// Full per-object culling decision: visible only when inside the
/// frustum AND not fully occluded by any occluder.
pub fn is_visible(
    frustum: &Frustum,
    camera: Vec3,
    object_center: Vec3,
    object_radius: f32,
    occluders: &[Occluder],
) -> bool {
    if !sphere_in_frustum(frustum, object_center, object_radius) {
        return false;
    }
    !occluders
        .iter()
        .any(|o| is_occluded(camera, object_center, object_radius, o))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn levels() -> Vec<LodLevel> {
        vec![
            LodLevel {
                min_distance: 0.0,
                mesh_ref: "tree_high.glb".into(),
                triangle_count: 10_000,
            },
            LodLevel {
                min_distance: 15.0,
                mesh_ref: "tree_mid.glb".into(),
                triangle_count: 2_000,
            },
            LodLevel {
                min_distance: 40.0,
                mesh_ref: "tree_low.glb".into(),
                triangle_count: 200,
            },
        ]
    }

    fn camera_frustum() -> Frustum {
        // Camera at origin looking down -Z, 90 deg FOV, 1:1 aspect.
        frustum_from_camera(
            [0.0, 0.0, 0.0],
            [0.0, 0.0, -1.0],
            [0.0, 1.0, 0.0],
            std::f32::consts::FRAC_PI_2,
            1.0,
            0.1,
            100.0,
        )
    }

    #[test]
    fn lod_switches_at_the_right_distances() {
        let model = LodModel::new("tree", levels()).unwrap();
        assert_eq!(model.select(0.0).unwrap().mesh_ref, "tree_high.glb");
        assert_eq!(model.select(14.9).unwrap().mesh_ref, "tree_high.glb");
        assert_eq!(model.select(15.0).unwrap().mesh_ref, "tree_mid.glb");
        assert_eq!(model.select(39.9).unwrap().mesh_ref, "tree_mid.glb");
        assert_eq!(model.select(40.0).unwrap().mesh_ref, "tree_low.glb");
        assert_eq!(model.select(10_000.0).unwrap().mesh_ref, "tree_low.glb");
        assert_eq!(model.triangles_at(5.0), Some(10_000));
        assert_eq!(model.triangles_at(20.0), Some(2_000));
        assert_eq!(model.triangles_at(100.0), Some(200));
    }

    #[test]
    fn empty_lod_selection_returns_none() {
        assert!(select_lod(&[], 10.0).is_none());
        let model = LodModel::new("empty", vec![]);
        assert!(model.is_none());
    }

    #[test]
    fn lod_model_sorts_levels_and_fills_level_zero() {
        let shuffled = vec![
            LodLevel {
                min_distance: 40.0,
                mesh_ref: "low".into(),
                triangle_count: 1,
            },
            LodLevel {
                min_distance: 10.0,
                mesh_ref: "mid".into(),
                triangle_count: 2,
            },
        ];
        let model = LodModel::new("x", shuffled).unwrap();
        // Level 0 auto-filled from the nearest level.
        assert_eq!(model.levels[0].min_distance, 0.0);
        assert_eq!(model.levels[0].mesh_ref, "mid");
        assert_eq!(model.select(5.0).unwrap().mesh_ref, "mid");
        assert_eq!(model.select(10.0).unwrap().mesh_ref, "mid");
        assert_eq!(model.select(40.0).unwrap().mesh_ref, "low");
        assert!(LodModel::new("x", vec![]).is_none());
    }

    #[test]
    fn lod_model_rejects_nan_threshold_and_keeps_finite_selection_ordered() {
        let invalid = vec![
            LodLevel {
                min_distance: 0.0,
                mesh_ref: "near".into(),
                triangle_count: 10,
            },
            LodLevel {
                min_distance: f32::NAN,
                mesh_ref: "invalid".into(),
                triangle_count: 5,
            },
            LodLevel {
                min_distance: 15.0,
                mesh_ref: "far".into(),
                triangle_count: 1,
            },
        ];
        assert!(LodModel::new("nan", invalid).is_none());

        let finite = LodModel::new(
            "finite",
            vec![
                LodLevel {
                    min_distance: 15.0,
                    mesh_ref: "far".into(),
                    triangle_count: 1,
                },
                LodLevel {
                    min_distance: 0.0,
                    mesh_ref: "near".into(),
                    triangle_count: 10,
                },
            ],
        )
        .unwrap();
        assert_eq!(finite.select(15.0).unwrap().mesh_ref, "far");
    }

    #[test]
    fn lod_model_rejects_negative_threshold() {
        let negative = vec![LodLevel {
            min_distance: -1.0,
            mesh_ref: "negative".into(),
            triangle_count: 1,
        }];
        assert!(LodModel::new("negative", negative).is_none());
    }

    #[test]
    fn duplicate_lod_thresholds_are_rejected_everywhere() {
        let duplicate_thresholds = vec![
            LodLevel {
                min_distance: 15.0,
                mesh_ref: "mid-a".into(),
                triangle_count: 5,
            },
            LodLevel {
                min_distance: 0.0,
                mesh_ref: "near".into(),
                triangle_count: 10,
            },
            LodLevel {
                min_distance: 15.0,
                mesh_ref: "mid-b".into(),
                triangle_count: 3,
            },
        ];

        assert!(LodModel::new("duplicate", duplicate_thresholds.clone()).is_none());
        assert!(select_lod(&duplicate_thresholds, 15.0).is_none());
        assert!(serde_json::from_str::<LodModel>(
            r#"{"model_id":"duplicate","levels":[{"min_distance":0.0,"mesh_ref":"near","triangle_count":10},{"min_distance":15.0,"mesh_ref":"mid-a","triangle_count":5},{"min_distance":15.0,"mesh_ref":"mid-b","triangle_count":3}]}"#
        )
        .is_err());
    }

    #[test]
    fn select_lod_handles_unsorted_public_and_deserialized_levels() {
        let unsorted = vec![
            LodLevel {
                min_distance: 0.0,
                mesh_ref: "near".into(),
                triangle_count: 10,
            },
            LodLevel {
                min_distance: 40.0,
                mesh_ref: "far".into(),
                triangle_count: 1,
            },
            LodLevel {
                min_distance: 10.0,
                mesh_ref: "mid".into(),
                triangle_count: 5,
            },
        ];
        assert_eq!(select_lod(&unsorted, 15.0).unwrap().mesh_ref, "mid");

        let thresholds_above_distance = [
            LodLevel {
                min_distance: 20.0,
                mesh_ref: "far".into(),
                triangle_count: 1,
            },
            LodLevel {
                min_distance: 10.0,
                mesh_ref: "mid".into(),
                triangle_count: 5,
            },
        ];
        assert_eq!(
            select_lod(&thresholds_above_distance, 5.0)
                .unwrap()
                .mesh_ref,
            "mid"
        );

        let model: LodModel = serde_json::from_str(
            r#"{"model_id":"unsorted","levels":[{"min_distance":0.0,"mesh_ref":"near","triangle_count":10},{"min_distance":40.0,"mesh_ref":"far","triangle_count":1},{"min_distance":10.0,"mesh_ref":"mid","triangle_count":5}]}"#,
        )
        .unwrap();
        assert_eq!(model.select(15.0).unwrap().mesh_ref, "mid");
    }

    #[test]
    fn lod_presets_have_sane_thresholds() {
        assert_eq!(LodPreset::Standard.thresholds(), &[15.0, 40.0]);
        assert_eq!(LodPreset::Aggressive.thresholds(), &[8.0, 20.0, 50.0]);
        assert!(LodPreset::Off.thresholds().is_empty());
    }

    #[test]
    fn frustum_keeps_in_front_and_hides_behind_and_off_side() {
        let f = camera_frustum();
        // Dead ahead, well inside.
        assert!(sphere_in_frustum(&f, [0.0, 0.0, -10.0], 1.0));
        // Behind the camera.
        assert!(!sphere_in_frustum(&f, [0.0, 0.0, 5.0], 1.0));
        // Far off to the side (90 deg FOV: at z=-10 the half-width is
        // 10, so x=20 is well outside even with radius 1).
        assert!(!sphere_in_frustum(&f, [20.0, 0.0, -10.0], 1.0));
        // Above the top plane.
        assert!(!sphere_in_frustum(&f, [0.0, 20.0, -10.0], 1.0));
        // Beyond the far plane.
        assert!(!sphere_in_frustum(&f, [0.0, 0.0, -150.0], 1.0));
        // Before the near plane.
        assert!(!sphere_in_frustum(&f, [0.0, 0.0, -0.01], 0.001));
        // Straddling the edge counts as visible (partially in).
        assert!(sphere_in_frustum(&f, [10.5, 0.0, -10.0], 1.0));
    }

    #[test]
    fn aabb_frustum_test_agrees_with_sphere_test() {
        let f = camera_frustum();
        assert!(aabb_in_frustum(&f, [-1.0, -1.0, -11.0], [1.0, 1.0, -9.0]));
        assert!(!aabb_in_frustum(&f, [5.0, 5.0, 5.0], [6.0, 6.0, 6.0]));
        assert!(!aabb_in_frustum(&f, [20.0, -1.0, -11.0], [22.0, 1.0, -9.0]));
        // Box straddling the side plane is kept.
        assert!(aabb_in_frustum(&f, [9.0, -1.0, -11.0], [11.0, 1.0, -9.0]));
    }

    #[test]
    fn occluder_hides_fully_behind_and_keeps_partially_visible() {
        let camera = [0.0, 0.0, 0.0];
        // Big wall sphere at z=-10, radius 5.
        let wall = Occluder {
            center: [0.0, 0.0, -10.0],
            radius: 5.0,
        };
        // Small object dead-centre behind it: hidden.
        assert!(is_occluded(camera, [0.0, 0.0, -20.0], 0.5, &wall));
        // Same distance but offset so it peeks out past the wall's
        // edge: kept. (Wall angular radius asin(0.5)=30 deg; the
        // object at x=8, z=-20 sits at atan(8/20)=21.8 deg with its
        // own angular radius ~1.4 deg -> 23.2 deg < 30 deg... it is
        // still inside! Use x=14: atan(14/20)=35 deg > 30 deg.)
        assert!(!is_occluded(camera, [14.0, 0.0, -20.0], 0.5, &wall));
        // Object just at the edge, half out: kept.
        // Separation atan(11/20)=28.8 deg + obj 1.4 deg = 30.2 > 30.
        assert!(!is_occluded(camera, [11.0, 0.0, -20.0], 0.5, &wall));
        // Object in FRONT of the occluder: never culled.
        assert!(!is_occluded(camera, [0.0, 0.0, -5.0], 0.5, &wall));
        // Object beside the occluder (same depth): kept.
        assert!(!is_occluded(camera, [10.0, 0.0, -10.0], 0.5, &wall));
    }

    #[test]
    fn occlusion_handles_large_finite_world_coordinates() {
        let wall = Occluder {
            center: [0.0, 0.0, -1.0e20],
            radius: 5.0e19,
        };
        assert!(is_occluded(
            [0.0, 0.0, 0.0],
            [0.0, 0.0, -2.0e20],
            1.0e18,
            &wall
        ));
    }

    #[test]
    fn is_visible_combines_frustum_and_occlusion() {
        let f = camera_frustum();
        let camera = [0.0, 0.0, 0.0];
        let wall = Occluder {
            center: [0.0, 0.0, -10.0],
            radius: 5.0,
        };
        assert!(is_visible(
            &f,
            camera,
            [0.0, 0.0, -5.0],
            0.5,
            &[wall.clone()]
        ));
        assert!(!is_visible(
            &f,
            camera,
            [0.0, 0.0, -20.0],
            0.5,
            &[wall.clone()]
        ));
        assert!(!is_visible(&f, camera, [0.0, 0.0, 5.0], 0.5, &[wall]));
        assert!(is_visible(&f, camera, [0.0, 0.0, -20.0], 0.5, &[]));
    }

    #[test]
    fn lod_model_serde_round_trip() {
        let model = LodModel::new("tree", levels()).unwrap();
        let json = serde_json::to_string(&model).unwrap();
        let back: LodModel = serde_json::from_str(&json).unwrap();
        assert_eq!(back, model);
        let occ = Occluder {
            center: [1.0, 2.0, 3.0],
            radius: 4.0,
        };
        let json = serde_json::to_string(&occ).unwrap();
        assert_eq!(serde_json::from_str::<Occluder>(&json).unwrap(), occ);
    }
}
