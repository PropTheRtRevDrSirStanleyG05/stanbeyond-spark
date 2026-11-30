//! Heightmap terrain model (3D) + sculpting brushes as pure functions.
//!
//! Editor seam: the terrain panel binds brush controls to [`Brush`]
//! (operation dropdown, radius/strength sliders, flatten target) and
//! applies them with [`Heightmap::apply_brush`]. The result exports as
//! a [`HeightfieldDescriptor`] — the exact shape the physics crate's
//! real `SharedShape::heightfield` needs (rows, cols, row-major
//! heights, world scale). See README.md: in v0.1 the physics crate
//! only builds a cuboid approximation for `ColliderKind::Heightfield`
//! because no height samples existed anywhere; this descriptor is the
//! missing input, and consuming it is a physics-crate follow-up (not
//! edited here).
//!
//! All operations are deterministic pure functions of the grid +
//! brush: same ops in the same order always give the same heights.

use serde::{Deserialize, Serialize};

/// How a brush's strength falls off from its centre. Dropdown in the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrushFalloff {
    /// Full strength out to the radius, then nothing.
    Constant,
    /// Linear falloff: 1 at the centre, 0 at the radius.
    Linear,
    /// Smooth (cosine) falloff: 1 at the centre, 0 at the radius.
    Smooth,
}

impl BrushFalloff {
    /// Falloff factor in [0, 1] for normalised distance `d` (0 = centre,
    /// 1 = radius edge).
    pub fn factor(&self, d: f32) -> f32 {
        if d.is_nan() {
            return 0.0;
        }
        let d = d.clamp(0.0, 1.0);
        match self {
            BrushFalloff::Constant => 1.0,
            BrushFalloff::Linear => 1.0 - d,
            BrushFalloff::Smooth => (1.0 + (std::f32::consts::PI * d).cos()) / 2.0,
        }
    }
}

/// Brush operation. Dropdown in the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrushOp {
    /// Add height: `h += strength * falloff`.
    Raise,
    /// Remove height: `h -= strength * falloff`.
    Lower,
    /// Move height toward the average of its neighbours in the brush.
    Smooth,
    /// Move height toward `target_height`: `h += (target - h) * strength * falloff`.
    Flatten,
}

/// One sculpting brush stroke's parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Brush {
    pub op: BrushOp,
    /// Centre of the brush in grid coordinates (floats; may sit between cells).
    pub center_x: f32,
    pub center_z: f32,
    /// Brush radius in grid cells.
    pub radius: f32,
    /// Strength per stroke (world units for Raise/Lower, 0–1 blend for Smooth/Flatten).
    pub strength: f32,
    pub falloff: BrushFalloff,
    /// Target height for `Flatten` (ignored by other ops).
    pub target_height: f32,
}

/// A heightmap terrain: a grid of heights in world units.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Heightmap {
    /// Cells along X.
    pub width: usize,
    /// Cells along Z.
    pub height: usize,
    /// World size of one cell (metres).
    pub cell_size_m: f32,
    /// Row-major heights (index = z * width + x).
    pub heights: Vec<f32>,
}

impl Heightmap {
    /// Flat terrain at `base_height`.
    ///
    /// If the dimensions overflow or the backing allocation cannot be
    /// reserved, the requested dimensions are retained and `heights` is empty.
    pub fn new(width: usize, height: usize, cell_size_m: f32, base_height: f32) -> Self {
        // Keep the requested dimensions, but leave an empty backing array
        // when its size overflows or cannot be reserved.
        let len = width.checked_mul(height).unwrap_or(0);
        let mut heights = Vec::new();
        if len > 0 && heights.try_reserve_exact(len).is_ok() {
            heights.resize(len, base_height);
        }
        Self {
            width,
            height,
            cell_size_m,
            heights,
        }
    }

    fn idx(&self, x: usize, z: usize) -> usize {
        z.checked_mul(self.width)
            .and_then(|row| row.checked_add(x))
            .unwrap_or(usize::MAX)
    }

    pub fn get(&self, x: usize, z: usize) -> Option<f32> {
        if x < self.width && z < self.height {
            self.heights.get(self.idx(x, z)).copied()
        } else {
            None
        }
    }

    pub fn set(&mut self, x: usize, z: usize, h: f32) {
        if x < self.width && z < self.height {
            let i = self.idx(x, z);
            if let Some(height) = self.heights.get_mut(i) {
                *height = h;
            }
        }
    }

    /// Minimum and maximum height in the map.
    pub fn min_max(&self) -> (f32, f32) {
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for &h in &self.heights {
            if h < lo {
                lo = h;
            }
            if h > hi {
                hi = h;
            }
        }
        (lo, hi)
    }

    /// Apply one brush stroke. Deterministic: cells are visited in
    /// fixed row-major order and Smooth reads from a snapshot taken
    /// before the stroke, so the result depends only on the grid +
    /// brush, never on iteration order or RNG.
    pub fn apply_brush(&mut self, brush: &Brush) {
        if !brush.radius.is_finite()
            || !brush.center_x.is_finite()
            || !brush.center_z.is_finite()
            || !brush.strength.is_finite()
            || (matches!(brush.op, BrushOp::Flatten) && !brush.target_height.is_finite())
            || brush.radius <= 0.0
            || self.width.checked_mul(self.height) != Some(self.heights.len())
            || self.width == 0
            || self.height == 0
        {
            return;
        }
        let r = brush.radius;
        let x0 = (brush.center_x - r).floor().max(0.0) as usize;
        let x1 = ((brush.center_x + r).ceil() as usize).min(self.width.saturating_sub(1));
        let z0 = (brush.center_z - r).floor().max(0.0) as usize;
        let z1 = ((brush.center_z + r).ceil() as usize).min(self.height.saturating_sub(1));
        if x1 < x0 || z1 < z0 || self.width == 0 || self.height == 0 {
            return;
        }
        // Smooth needs the pre-stroke heights; snapshot once.
        let before = self.heights.clone();
        for z in z0..=z1 {
            for x in x0..=x1 {
                let dx = x as f32 - brush.center_x;
                let dz = z as f32 - brush.center_z;
                let d = (dx * dx + dz * dz).sqrt() / r;
                if d > 1.0 {
                    continue;
                }
                let f = brush.falloff.factor(d);
                let i = self.idx(x, z);
                match brush.op {
                    BrushOp::Raise => self.heights[i] += brush.strength * f,
                    BrushOp::Lower => self.heights[i] -= brush.strength * f,
                    BrushOp::Smooth => {
                        // Average of the 3x3 neighbourhood (pre-stroke).
                        let mut sum = 0.0f32;
                        let mut n = 0u32;
                        for nz in z.saturating_sub(1)..=(z + 1).min(self.height - 1) {
                            for nx in x.saturating_sub(1)..=(x + 1).min(self.width - 1) {
                                sum += before[nz * self.width + nx];
                                n += 1;
                            }
                        }
                        let avg = sum / n as f32;
                        self.heights[i] += (avg - before[i]) * brush.strength.clamp(0.0, 1.0) * f;
                    }
                    BrushOp::Flatten => {
                        self.heights[i] += (brush.target_height - self.heights[i])
                            * brush.strength.clamp(0.0, 1.0)
                            * f;
                    }
                }
            }
        }
    }

    /// Export the descriptor the physics crate needs for a real
    /// Rapier heightfield: rows/cols, row-major heights, world scale.
    /// `origin` is the world position of the (0, 0) corner.
    pub fn to_heightfield_descriptor(&self, origin: [f32; 3]) -> HeightfieldDescriptor {
        HeightfieldDescriptor {
            rows: self.height,
            cols: self.width,
            heights: self.heights.clone(),
            scale: [
                self.width as f32 * self.cell_size_m,
                1.0,
                self.height as f32 * self.cell_size_m,
            ],
            origin,
        }
    }

    /// Rebuild a heightmap from a descriptor (the inverse of
    /// [`Heightmap::to_heightfield_descriptor`]; `cell_size_m` is
    /// recovered from `scale[0] / cols`).
    pub fn from_heightfield_descriptor(d: &HeightfieldDescriptor) -> Option<Self> {
        let expected_len = d.rows.checked_mul(d.cols)?;
        if d.rows == 0 || d.cols == 0 || d.heights.len() != expected_len {
            return None;
        }
        let cell_size_m = if d.cols > 0 {
            d.scale[0] / d.cols as f32
        } else {
            1.0
        };
        Some(Self {
            width: d.cols,
            height: d.rows,
            cell_size_m,
            heights: d.heights.clone(),
        })
    }
}

/// The heightfield descriptor handed to the physics crate.
///
/// Field-for-field the input a real `SharedShape::heightfield` needs:
/// `nrows`/`ncols`, heights in row-major order, and a world `scale`
/// (`[x_extent, y_scale, z_extent]`). This is the seam the physics
/// worker consumes; see README.md.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeightfieldDescriptor {
    pub rows: usize,
    pub cols: usize,
    pub heights: Vec<f32>,
    pub scale: [f32; 3],
    pub origin: [f32; 3],
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat_map() -> Heightmap {
        Heightmap::new(10, 10, 1.0, 0.0)
    }

    fn brush(op: BrushOp) -> Brush {
        Brush {
            op,
            center_x: 5.0,
            center_z: 5.0,
            radius: 2.0,
            strength: 1.0,
            falloff: BrushFalloff::Linear,
            target_height: 0.0,
        }
    }

    #[test]
    fn raise_brush_changes_heights_deterministically() {
        let mut a = flat_map();
        let mut b = flat_map();
        a.apply_brush(&brush(BrushOp::Raise));
        b.apply_brush(&brush(BrushOp::Raise));
        assert_eq!(
            a, b,
            "same brush on identical maps must give identical heights"
        );
        assert!(
            (a.get(5, 5).unwrap() - 1.0).abs() < 1e-6,
            "centre gets full strength"
        );
        // Linear falloff at distance 1 of radius 2 -> factor 0.5.
        assert!(
            (a.get(6, 5).unwrap() - 0.5).abs() < 1e-6,
            "1 cell out gets half strength"
        );
        // Distance 2 == radius -> factor 0.
        assert!(
            (a.get(7, 5).unwrap() - 0.0).abs() < 1e-6,
            "edge gets nothing"
        );
        // Far outside the brush untouched.
        assert!((a.get(0, 0).unwrap() - 0.0).abs() < 1e-6);
    }

    #[test]
    fn lower_brush_is_raise_inverted() {
        let mut a = flat_map();
        a.apply_brush(&brush(BrushOp::Raise));
        let mut b = flat_map();
        b.apply_brush(&brush(BrushOp::Lower));
        for (ha, hb) in a.heights.iter().zip(b.heights.iter()) {
            assert!((ha + hb).abs() < 1e-6, "lower must mirror raise");
        }
    }

    #[test]
    fn smooth_brush_reduces_spread() {
        let mut m = flat_map();
        m.set(5, 5, 10.0);
        let (lo, hi) = m.min_max();
        assert_eq!((lo, hi), (0.0, 10.0));
        let mut b = brush(BrushOp::Smooth);
        b.radius = 3.0;
        b.strength = 1.0;
        m.apply_brush(&b);
        let (lo2, hi2) = m.min_max();
        assert!(hi2 < 10.0, "peak must drop after smoothing: {hi2}");
        assert!(
            lo2 >= 0.0,
            "smoothing never goes below the floor here: {lo2}"
        );
        assert!(hi2 - lo2 < hi - lo, "spread must shrink");
    }

    #[test]
    fn flatten_brush_converges_to_target() {
        let mut m = flat_map();
        m.set(5, 5, 4.0);
        m.set(4, 5, -2.0);
        let mut b = brush(BrushOp::Flatten);
        b.target_height = 1.0;
        b.strength = 1.0;
        b.falloff = BrushFalloff::Constant;
        m.apply_brush(&b);
        assert!((m.get(5, 5).unwrap() - 1.0).abs() < 1e-6);
        assert!((m.get(4, 5).unwrap() - 1.0).abs() < 1e-6);
        // Outside the brush radius the terrain is untouched.
        assert!((m.get(0, 0).unwrap() - 0.0).abs() < 1e-6);
    }

    #[test]
    fn falloff_factors_are_correct() {
        assert!((BrushFalloff::Linear.factor(0.0) - 1.0).abs() < 1e-6);
        assert!((BrushFalloff::Linear.factor(0.5) - 0.5).abs() < 1e-6);
        assert!((BrushFalloff::Linear.factor(1.0) - 0.0).abs() < 1e-6);
        assert!((BrushFalloff::Smooth.factor(0.5) - 0.5).abs() < 1e-6);
        assert!((BrushFalloff::Constant.factor(0.9) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn nan_falloff_distance_returns_a_finite_factor() {
        for falloff in [
            BrushFalloff::Constant,
            BrushFalloff::Linear,
            BrushFalloff::Smooth,
        ] {
            let factor = falloff.factor(f32::NAN);
            assert!(factor.is_finite() && (0.0..=1.0).contains(&factor));
        }
    }

    #[test]
    fn heightfield_descriptor_round_trips() {
        let mut m = flat_map();
        m.apply_brush(&brush(BrushOp::Raise));
        let d = m.to_heightfield_descriptor([0.0, 0.0, 0.0]);
        assert_eq!(d.rows, 10);
        assert_eq!(d.cols, 10);
        assert_eq!(d.heights.len(), 100);
        assert!(
            (d.scale[0] - 10.0).abs() < 1e-6,
            "x extent = cols * cell_size"
        );
        // Serde round-trip of the descriptor itself.
        let json = serde_json::to_string(&d).unwrap();
        let back: HeightfieldDescriptor = serde_json::from_str(&json).unwrap();
        assert_eq!(d, back);
        // And back into a heightmap with identical heights.
        let m2 = Heightmap::from_heightfield_descriptor(&back).expect("descriptor must rebuild");
        assert_eq!(m, m2);
        // Malformed descriptors are refused.
        let mut bad = d.clone();
        bad.heights.pop();
        assert!(Heightmap::from_heightfield_descriptor(&bad).is_none());
    }

    #[test]
    fn heightmap_serde_round_trip() {
        let mut m = flat_map();
        m.apply_brush(&brush(BrushOp::Raise));
        let json = serde_json::to_string(&m).unwrap();
        let back: Heightmap = serde_json::from_str(&json).unwrap();
        assert_eq!(m, back);
    }

    #[test]
    fn malformed_heightmap_arrays_are_safe_for_access_and_brushing() {
        let json = r#"{"width":2,"height":2,"cell_size_m":1.0,"heights":[3.0]}"#;
        let mut malformed: Heightmap = serde_json::from_str(json).unwrap();
        assert_eq!(malformed.get(0, 0), Some(3.0));
        assert_eq!(malformed.get(1, 0), None);
        malformed.set(1, 0, 7.0);
        assert_eq!(malformed.heights, vec![3.0]);
        malformed.apply_brush(&brush(BrushOp::Raise));
        assert_eq!(malformed.heights, vec![3.0]);
    }

    #[test]
    fn non_finite_brush_parameters_are_noops() {
        let cases = [
            (|b: &mut Brush| b.strength = f32::NAN),
            (|b: &mut Brush| b.strength = f32::INFINITY),
            (|b: &mut Brush| b.center_x = f32::NAN),
            (|b: &mut Brush| b.center_z = f32::INFINITY),
            (|b: &mut Brush| b.radius = f32::NAN),
            (|b: &mut Brush| b.radius = f32::INFINITY),
        ];
        for configure in cases {
            let mut map = flat_map();
            let before = map.clone();
            let mut stroke = brush(BrushOp::Raise);
            configure(&mut stroke);
            map.apply_brush(&stroke);
            assert_eq!(map, before, "non-finite brush parameter must be a no-op");
        }
        for target_height in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut map = flat_map();
            let before = map.clone();
            let mut stroke = brush(BrushOp::Flatten);
            stroke.target_height = target_height;
            map.apply_brush(&stroke);
            assert_eq!(map, before, "non-finite flatten target must be a no-op");
        }
    }

    #[test]
    fn overflowing_dimensions_are_rejected_without_panicking() {
        let descriptor = HeightfieldDescriptor {
            rows: usize::MAX,
            cols: 2,
            heights: vec![],
            scale: [1.0; 3],
            origin: [0.0; 3],
        };
        assert!(Heightmap::from_heightfield_descriptor(&descriptor).is_none());

        let map = Heightmap::new(usize::MAX, 2, 1.0, 0.0);
        assert!(map.heights.is_empty());
        assert_eq!(map.get(usize::MAX - 1, 1), None);
    }

    #[test]
    fn unallocatable_non_overflowing_dimensions_fall_back_without_panicking() {
        let map = Heightmap::new(usize::MAX, 1, 1.0, 2.0);
        assert_eq!(map.width, usize::MAX);
        assert_eq!(map.height, 1);
        assert!(map.heights.is_empty());
        assert_eq!(map.get(usize::MAX - 1, 0), None);
    }
}
