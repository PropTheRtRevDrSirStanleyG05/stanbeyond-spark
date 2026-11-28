//! Camera system — follow / shake / zoom + split-screen, dropdown-driven.
//!
//! The editor exposes every setting as a dropdown or a number field:
//! `mode` is a [`CameraMode`] dropdown (Follow / Fixed / Shake / Zoom),
//! the target is an object-id dropdown, smoothing / trauma / zoom are
//! numbers, and split-screen layout is a [`SplitScreenLayout`] dropdown.
//! This crate is the model + headless update math only: [`Camera::update`]
//! produces a plain-numbers [`ViewTransform`] the renderer consumes, and
//! [`SplitScreen::viewports`] tiles the frame into plain [`Rect`]s. It
//! knows nothing about wgpu, GPUI, or the renderer.
//!
//! # Determinism
//!
//! Shake offsets use a deterministic hash of (camera id, time) — no RNG —
//! so the same update sequence always yields the same transform, which is
//! what makes the shake tests exact instead of statistical.

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CameraError {
    #[error("split-screen needs 2–4 cameras, got {0}")]
    BadCameraCount(usize),
    #[error("serde error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// A rectangle in screen space (pixels) or world space, depending on use.
/// Origin is the top-left corner.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn area(&self) -> f32 {
        self.w * self.h
    }

    /// True when the interiors overlap (touching edges do not count).
    pub fn overlaps(&self, other: &Rect) -> bool {
        self.x < other.x + other.w
            && other.x < self.x + self.w
            && self.y < other.y + other.h
            && other.y < self.y + self.h
    }
}

/// Camera behaviour — one dropdown value in the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CameraMode {
    /// Smoothly follow `target_id` / the supplied target position.
    Follow,
    /// Stay where it is; shake and zoom still apply.
    Fixed,
    /// Like Fixed, but with screen shake active (trauma > 0).
    Shake,
    /// Zoom toward `zoom_target`; position follows like Fixed unless a
    /// target is supplied, in which case it follows too.
    Zoom,
}

/// One camera. All fields are plain values so the editor can bind them
/// directly to dropdowns / number fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Camera {
    pub id: String,
    pub mode: CameraMode,
    /// Object id this camera follows (editor dropdown of scene objects).
    /// `None` means "no target — stay / use the supplied position".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    /// Current centre of the view, in world units.
    pub position: (f32, f32),
    /// Follow responsiveness: higher = snappier. Exponential smoothing
    /// rate in 1/s; 5.0 is a good default.
    pub smoothing: f32,
    /// Current shake energy, 0.0 (still) to 1.0 (violent). Decays over time.
    pub trauma: f32,
    /// Trauma lost per second.
    pub trauma_decay: f32,
    /// Current zoom (1.0 = normal; > 1 zooms in).
    pub zoom: f32,
    /// Zoom the camera interpolates toward.
    pub zoom_target: f32,
    /// Zoom interpolation rate in 1/s.
    pub zoom_speed: f32,
    /// Screen area this camera draws into (the full frame for one camera).
    pub viewport: Rect,
    /// Internal clock, advanced by `update`. Drives deterministic shake.
    #[serde(default)]
    pub time: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            id: "cam-1".to_string(),
            mode: CameraMode::Follow,
            target_id: None,
            position: (0.0, 0.0),
            smoothing: 5.0,
            trauma: 0.0,
            trauma_decay: 1.0,
            zoom: 1.0,
            zoom_target: 1.0,
            zoom_speed: 4.0,
            viewport: Rect::new(0.0, 0.0, 1280.0, 720.0),
            time: 0.0,
        }
    }
}

impl Camera {
    pub fn new(id: impl Into<String>) -> Self {
        Self { id: id.into(), ..Self::default() }
    }

    /// Add shake energy (clamped to 0.0–1.0). A hit might add 0.3, an
    /// explosion 0.8. The editor exposes this as the "Shake" amount on
    /// event rows; gameplay code calls it from collision / damage hooks.
    pub fn add_trauma(&mut self, amount: f32) {
        self.trauma = (self.trauma + amount).clamp(0.0, 1.0);
    }

    /// Deterministic shake offset at the current time, in world units.
    /// Magnitude scales with `trauma^2` (small shakes stay subtle) and
    /// the direction is a hash of (camera id, time) so replays match.
    fn shake_offset(&self) -> (f32, f32) {
        if self.trauma <= 0.0 {
            return (0.0, 0.0);
        }
        let mag = self.trauma * self.trauma * 12.0;
        let seed = self.id.bytes().fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
        let t = self.time * 47.0 + seed as f32 * 0.013;
        // Cheap deterministic pseudo-noise: two incommensurate sines.
        let ox = (t.sin() * 0.7 + (t * 1.7).sin() * 0.3) * mag;
        let oy = ((t * 1.3 + 1.7).sin() * 0.7 + (t * 2.3).sin() * 0.3) * mag;
        (ox, oy)
    }

    /// Advance the camera by `dt` seconds and return the view transform.
    ///
    /// `target` is the current world position of `target_id` (looked up by
    /// the caller — this crate never touches the scene). `None` means the
    /// target is absent this frame; Follow then holds position.
    ///
    /// - Follow / Zoom with a target: exponential smoothing toward it,
    ///   `pos += (target - pos) * (1 - exp(-smoothing * dt))`.
    /// - Zoom always interpolates toward `zoom_target` at `zoom_speed`.
    /// - Trauma decays linearly at `trauma_decay` per second.
    pub fn update(&mut self, dt: f32, target: Option<(f32, f32)>) -> ViewTransform {
        if dt > 0.0 {
            self.time += dt;
        }
        // Follow.
        if matches!(self.mode, CameraMode::Follow | CameraMode::Zoom) {
            if let Some((tx, ty)) = target {
                let k = if dt > 0.0 { 1.0 - (-self.smoothing * dt).exp() } else { 0.0 };
                self.position.0 += (tx - self.position.0) * k;
                self.position.1 += (ty - self.position.1) * k;
            }
        }
        // Zoom interpolation (all modes: a Fixed camera can still zoom).
        let kz = if dt > 0.0 { 1.0 - (-self.zoom_speed * dt).exp() } else { 0.0 };
        self.zoom += (self.zoom_target - self.zoom) * kz;
        // Shake decay.
        if dt > 0.0 {
            self.trauma = (self.trauma - self.trauma_decay * dt).max(0.0);
        }
        let (sx, sy) = self.shake_offset();
        ViewTransform {
            center_x: self.position.0,
            center_y: self.position.1,
            zoom: self.zoom,
            shake_x: sx,
            shake_y: sy,
            viewport: self.viewport,
        }
    }

    pub fn to_json(&self) -> Result<String, CameraError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn from_json(json: &str) -> Result<Self, CameraError> {
        Ok(serde_json::from_str(json)?)
    }
}

/// The result of one [`Camera::update`]: plain numbers the renderer turns
/// into a view matrix. `shake_x` / `shake_y` are added to the centre by
/// the renderer (they are kept separate so the editor can display them).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ViewTransform {
    pub center_x: f32,
    pub center_y: f32,
    pub zoom: f32,
    pub shake_x: f32,
    pub shake_y: f32,
    pub viewport: Rect,
}

/// Split-screen arrangement — one dropdown value in the editor.
///
/// - `Horizontal`: cameras side by side in a row (split by vertical lines).
/// - `Vertical`: cameras stacked in a column (split by horizontal lines).
/// - `Grid`: 2×2 grid (only meaningful with 4 cameras; with 2–3 cameras
///   the first row fills left-to-right, then the second row).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SplitScreenLayout {
    Horizontal,
    Vertical,
    Grid,
}

/// 2–4 cameras sharing one frame for local multiplayer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SplitScreen {
    pub layout: SplitScreenLayout,
    pub cameras: Vec<Camera>,
    /// The full frame (screen) these cameras tile.
    pub frame: Rect,
}

impl SplitScreen {
    /// Create a split-screen set. Fails unless there are 2–4 cameras.
    pub fn new(layout: SplitScreenLayout, cameras: Vec<Camera>, frame: Rect) -> Result<Self, CameraError> {
        if cameras.len() < 2 || cameras.len() > 4 {
            return Err(CameraError::BadCameraCount(cameras.len()));
        }
        let mut s = Self { layout, cameras, frame };
        s.assign_viewports();
        Ok(s)
    }

    /// Viewport rects for each camera, in camera order. They tile `frame`
    /// exactly: no overlaps, no gaps (the last rect in each row/column
    /// absorbs any float remainder).
    pub fn viewports(&self) -> Vec<Rect> {
        self.cameras.iter().map(|c| c.viewport).collect()
    }

    /// Recompute each camera's `viewport` from the layout + frame.
    pub fn assign_viewports(&mut self) {
        let n = self.cameras.len();
        let f = self.frame;
        let rects: Vec<Rect> = match self.layout {
            SplitScreenLayout::Horizontal => (0..n)
                .map(|i| {
                    let w = f.w / n as f32;
                    let x = f.x + w * i as f32;
                    // Last column absorbs the remainder so the tiling is exact.
                    let w = if i == n - 1 { f.x + f.w - x } else { w };
                    Rect::new(x, f.y, w, f.h)
                })
                .collect(),
            SplitScreenLayout::Vertical => (0..n)
                .map(|i| {
                    let h = f.h / n as f32;
                    let y = f.y + h * i as f32;
                    let h = if i == n - 1 { f.y + f.h - y } else { h };
                    Rect::new(f.x, y, f.w, h)
                })
                .collect(),
            SplitScreenLayout::Grid => {
                // 2 columns; rows = ceil(n / 2). A final row with a single
                // camera spans the full width so the frame stays tiled
                // with no gaps (3 cameras: two on top, one wide below).
                let cols = 2usize;
                let rows = n.div_ceil(2);
                (0..n)
                    .map(|i| {
                        let row = i / cols;
                        let cols_in_row = (n - row * cols).min(cols);
                        let col = i % cols;
                        let w = f.w / cols_in_row as f32;
                        let h = f.h / rows as f32;
                        let x = f.x + w * col as f32;
                        let y = f.y + h * row as f32;
                        let w = if col == cols_in_row - 1 { f.x + f.w - x } else { w };
                        let h = if row == rows - 1 { f.y + f.h - y } else { h };
                        Rect::new(x, y, w, h)
                    })
                    .collect()
            }
        };
        for (cam, r) in self.cameras.iter_mut().zip(rects) {
            cam.viewport = r;
        }
    }

    /// Advance every camera one step. `targets[i]` is the world position
    /// of camera `i`'s target this frame (or `None`).
    pub fn update_all(&mut self, dt: f32, targets: &[Option<(f32, f32)>]) -> Vec<ViewTransform> {
        self.cameras
            .iter_mut()
            .enumerate()
            .map(|(i, cam)| cam.update(dt, targets.get(i).copied().flatten()))
            .collect()
    }

    pub fn to_json(&self) -> Result<String, CameraError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn from_json(json: &str) -> Result<Self, CameraError> {
        Ok(serde_json::from_str(json)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f32, b: f32, eps: f32) -> bool {
        (a - b).abs() <= eps
    }

    #[test]
    fn follow_converges_on_target() {
        let mut cam = Camera::new("p1");
        cam.mode = CameraMode::Follow;
        cam.position = (0.0, 0.0);
        cam.smoothing = 5.0;
        // Fixed target at (100, 50); step 60 fps for 3 seconds.
        let mut last = cam.update(1.0 / 60.0, Some((100.0, 50.0)));
        for _ in 0..180 {
            last = cam.update(1.0 / 60.0, Some((100.0, 50.0)));
        }
        assert!(approx(last.center_x, 100.0, 0.01), "x={}", last.center_x);
        assert!(approx(last.center_y, 50.0, 0.01), "y={}", last.center_y);
        // It approaches monotonically: after 0.2s it must already be well
        // on its way (1 - exp(-5*0.2) = 63% of the distance).
        let mut cam2 = Camera::new("p1");
        cam2.smoothing = 5.0;
        for _ in 0..12 {
            cam2.update(1.0 / 60.0, Some((100.0, 0.0)));
        }
        assert!(cam2.position.0 > 50.0 && cam2.position.0 < 100.0, "x={}", cam2.position.0);
    }

    #[test]
    fn follow_holds_without_target() {
        let mut cam = Camera::new("p1");
        cam.position = (7.0, 8.0);
        let t = cam.update(0.5, None);
        assert_eq!((t.center_x, t.center_y), (7.0, 8.0));
    }

    #[test]
    fn shake_decays_to_zero() {
        let mut cam = Camera::new("shaky");
        cam.mode = CameraMode::Shake;
        cam.trauma = 1.0;
        cam.trauma_decay = 1.0;
        // Shake is non-zero while trauma lasts.
        let t0 = cam.update(0.05, None);
        assert!(t0.shake_x != 0.0 || t0.shake_y != 0.0, "shake should be active at trauma ~0.95");
        // After 1s of decay trauma hits 0 and shake is exactly zero.
        for _ in 0..20 {
            cam.update(0.05, None);
        }
        assert_eq!(cam.trauma, 0.0);
        let t = cam.update(0.05, None);
        assert_eq!((t.shake_x, t.shake_y), (0.0, 0.0));
    }

    #[test]
    fn shake_magnitude_scales_with_trauma_squared() {
        let mut a = Camera::new("same");
        a.trauma = 1.0;
        a.trauma_decay = 0.0; // hold trauma steady for the comparison
        let mut b = Camera::new("same");
        b.trauma = 0.5;
        b.trauma_decay = 0.0;
        let ta = a.update(0.016, None);
        let tb = b.update(0.016, None);
        let ma = (ta.shake_x.powi(2) + ta.shake_y.powi(2)).sqrt();
        let mb = (tb.shake_x.powi(2) + tb.shake_y.powi(2)).sqrt();
        // Same seed + time, so the direction matches and magnitudes are
        // in the ratio 1.0^2 : 0.5^2 = 4 : 1.
        assert!(approx(ma, mb * 4.0, 0.01), "ma={ma} mb={mb}");
    }

    #[test]
    fn shake_is_deterministic() {
        let mut a = Camera::new("det");
        a.trauma = 0.8;
        a.trauma_decay = 0.0;
        let mut b = Camera::new("det");
        b.trauma = 0.8;
        b.trauma_decay = 0.0;
        for _ in 0..30 {
            let ta = a.update(0.016, None);
            let tb = b.update(0.016, None);
            assert_eq!(ta, tb);
        }
    }

    #[test]
    fn zoom_interpolates_to_target() {
        let mut cam = Camera::new("z");
        cam.mode = CameraMode::Zoom;
        cam.zoom = 1.0;
        cam.zoom_target = 2.0;
        cam.zoom_speed = 4.0;
        let mut last = cam.update(1.0 / 60.0, None);
        for _ in 0..180 {
            last = cam.update(1.0 / 60.0, None);
        }
        assert!(approx(last.zoom, 2.0, 0.01), "zoom={}", last.zoom);
        // Halfway check: after ~0.17s (1 - exp(-4*0.17) = 50%) zoom ~1.5.
        let mut cam2 = Camera::new("z");
        cam2.zoom = 1.0;
        cam2.zoom_target = 2.0;
        cam2.zoom_speed = 4.0;
        for _ in 0..10 {
            cam2.update(1.0 / 60.0, None);
        }
        assert!(approx(cam2.zoom, 1.5, 0.1), "zoom={}", cam2.zoom);
    }

    #[test]
    fn trauma_clamped_to_one() {
        let mut cam = Camera::new("c");
        cam.add_trauma(0.7);
        cam.add_trauma(0.7);
        assert_eq!(cam.trauma, 1.0);
    }

    fn assert_tiles_frame(rects: &[Rect], frame: Rect) {
        // No overlaps.
        for i in 0..rects.len() {
            for j in i + 1..rects.len() {
                assert!(!rects[i].overlaps(&rects[j]), "rects {i} and {j} overlap: {:?} vs {:?}", rects[i], rects[j]);
            }
        }
        // Areas sum to the frame area (no gaps, no overflow).
        let total: f32 = rects.iter().map(|r| r.area()).sum();
        assert!(approx(total, frame.area(), 0.5), "total area {total} != frame {}", frame.area());
        // Every rect lies inside the frame.
        for r in rects {
            assert!(r.x >= frame.x - 1e-4 && r.y >= frame.y - 1e-4);
            assert!(r.x + r.w <= frame.x + frame.w + 1e-4);
            assert!(r.y + r.h <= frame.y + frame.h + 1e-4);
        }
    }

    #[test]
    fn split_screen_tiles_without_overlap() {
        let frame = Rect::new(0.0, 0.0, 1280.0, 720.0);
        for layout in [SplitScreenLayout::Horizontal, SplitScreenLayout::Vertical, SplitScreenLayout::Grid] {
            for n in 2..=4 {
                let cams: Vec<Camera> = (0..n).map(|i| Camera::new(format!("p{i}"))).collect();
                let ss = SplitScreen::new(layout, cams, frame).unwrap();
                let rects = ss.viewports();
                assert_eq!(rects.len(), n);
                assert_tiles_frame(&rects, frame);
            }
        }
    }

    #[test]
    fn split_screen_layout_shapes() {
        let frame = Rect::new(0.0, 0.0, 1280.0, 720.0);
        // Horizontal 2-way: two 640-wide columns.
        let cams: Vec<Camera> = (0..2).map(|i| Camera::new(format!("p{i}"))).collect();
        let ss = SplitScreen::new(SplitScreenLayout::Horizontal, cams, frame).unwrap();
        assert_eq!(ss.viewports(), vec![Rect::new(0.0, 0.0, 640.0, 720.0), Rect::new(640.0, 0.0, 640.0, 720.0)]);
        // Vertical 2-way: two 360-tall rows.
        let cams: Vec<Camera> = (0..2).map(|i| Camera::new(format!("p{i}"))).collect();
        let ss = SplitScreen::new(SplitScreenLayout::Vertical, cams, frame).unwrap();
        assert_eq!(ss.viewports(), vec![Rect::new(0.0, 0.0, 1280.0, 360.0), Rect::new(0.0, 360.0, 1280.0, 360.0)]);
        // Grid 3-way: two on top, one wide below (no gap).
        let cams: Vec<Camera> = (0..3).map(|i| Camera::new(format!("p{i}"))).collect();
        let ss = SplitScreen::new(SplitScreenLayout::Grid, cams, frame).unwrap();
        assert_eq!(
            ss.viewports(),
            vec![
                Rect::new(0.0, 0.0, 640.0, 360.0),
                Rect::new(640.0, 0.0, 640.0, 360.0),
                Rect::new(0.0, 360.0, 1280.0, 360.0),
            ]
        );
        // Grid 4-way: four 640x360 quadrants.
        let cams: Vec<Camera> = (0..4).map(|i| Camera::new(format!("p{i}"))).collect();
        let ss = SplitScreen::new(SplitScreenLayout::Grid, cams, frame).unwrap();
        assert_eq!(
            ss.viewports(),
            vec![
                Rect::new(0.0, 0.0, 640.0, 360.0),
                Rect::new(640.0, 0.0, 640.0, 360.0),
                Rect::new(0.0, 360.0, 640.0, 360.0),
                Rect::new(640.0, 360.0, 640.0, 360.0),
            ]
        );
    }

    #[test]
    fn split_screen_rejects_bad_counts() {
        let frame = Rect::new(0.0, 0.0, 1280.0, 720.0);
        assert!(matches!(
            SplitScreen::new(SplitScreenLayout::Horizontal, vec![Camera::new("only")], frame),
            Err(CameraError::BadCameraCount(1))
        ));
        let five: Vec<Camera> = (0..5).map(|i| Camera::new(format!("p{i}"))).collect();
        assert!(matches!(
            SplitScreen::new(SplitScreenLayout::Grid, five, frame),
            Err(CameraError::BadCameraCount(5))
        ));
    }

    #[test]
    fn split_screen_update_all_follows_each_target() {
        let frame = Rect::new(0.0, 0.0, 1280.0, 720.0);
        let cams: Vec<Camera> = (0..2).map(|i| Camera::new(format!("p{i}"))).collect();
        let mut ss = SplitScreen::new(SplitScreenLayout::Horizontal, cams, frame).unwrap();
        for _ in 0..180 {
            ss.update_all(1.0 / 60.0, &[Some((100.0, 0.0)), Some((-50.0, 25.0))]);
        }
        let ts = ss.update_all(0.0, &[Some((100.0, 0.0)), Some((-50.0, 25.0))]);
        assert!(approx(ts[0].center_x, 100.0, 0.1));
        assert!(approx(ts[1].center_x, -50.0, 0.1));
        assert!(approx(ts[1].center_y, 25.0, 0.1));
    }

    #[test]
    fn serde_round_trip() {
        let cam = Camera::new("hero");
        let back = Camera::from_json(&cam.to_json().unwrap()).unwrap();
        assert_eq!(cam, back);
        let frame = Rect::new(0.0, 0.0, 1280.0, 720.0);
        let cams: Vec<Camera> = (0..2).map(|i| Camera::new(format!("p{i}"))).collect();
        let ss = SplitScreen::new(SplitScreenLayout::Grid, cams, frame).unwrap();
        let back = SplitScreen::from_json(&ss.to_json().unwrap()).unwrap();
        assert_eq!(ss, back);
    }
}
