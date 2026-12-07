//! Camera system — follow / shake / zoom + split-screen, dropdown-driven.
//!
//! The editor exposes every setting as a dropdown or a number field:
//! `mode` is a [`CameraMode`] dropdown (Follow / Fixed / Shake / Zoom),
//! the target is an object-id dropdown, smoothing / trauma / zoom are
//! numbers, and split-screen layout is a [`SplitScreenLayout`] dropdown.
//! This crate is the model + headless update math only: [`Camera::update`]
//! produces a plain-numbers [`ViewTransform`] for a caller to consume, and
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

// The shake frequencies (1.0, 1.7, 1.3, 2.3) share a 20π period in `t`.
const SHAKE_TIME_PERIOD: f32 = 20.0 * std::f32::consts::PI / 47.0;

#[derive(Debug, Error)]
pub enum CameraError {
    #[error("split-screen needs 2–4 cameras, got {0}")]
    BadCameraCount(usize),
    #[error("rectangle components and edges must be finite")]
    InvalidRect,
    #[error("serde error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// A rectangle in screen space (pixels) or world space, depending on use.
/// Origin is the top-left corner.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "RectRaw")]
pub struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

#[derive(Deserialize)]
struct RectRaw {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl TryFrom<RectRaw> for Rect {
    type Error = CameraError;

    fn try_from(raw: RectRaw) -> Result<Self, Self::Error> {
        Self::try_new(raw.x, raw.y, raw.w, raw.h)
    }
}

impl Rect {
    /// Construct a rectangle after checking that its fields and far edges are finite.
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self::try_new(x, y, w, h).expect("rectangle values and edges must be finite")
    }

    /// Fallible constructor for values originating from user input or calculations.
    pub fn try_new(x: f32, y: f32, w: f32, h: f32) -> Result<Self, CameraError> {
        if ![x, y, w, h].into_iter().all(f32::is_finite)
            || !(x + w).is_finite()
            || !(y + h).is_finite()
        {
            return Err(CameraError::InvalidRect);
        }
        Ok(Self { x, y, w, h })
    }

    /// Whether all rectangle components and derived far edges are finite.
    pub fn is_finite(&self) -> bool {
        [self.x, self.y, self.w, self.h]
            .into_iter()
            .all(f32::is_finite)
            && (self.x + self.w).is_finite()
            && (self.y + self.h).is_finite()
    }

    pub fn x(&self) -> f32 {
        self.x
    }

    pub fn y(&self) -> f32 {
        self.y
    }

    pub fn width(&self) -> f32 {
        self.w
    }

    pub fn height(&self) -> f32 {
        self.h
    }

    /// Product of width and height; an extremely large valid rectangle can
    /// overflow this `f32`. Use [`checked_area`](Self::checked_area) when the
    /// result must be finite.
    pub fn area(&self) -> f32 {
        self.w * self.h
    }

    /// Return the area only when the product is representable as a finite `f32`.
    pub fn checked_area(&self) -> Option<f32> {
        let area = self.w * self.h;
        area.is_finite().then_some(area)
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
        Self {
            id: id.into(),
            ..Self::default()
        }
    }

    /// Add shake energy (clamped to 0.0–1.0). A hit might add 0.3, an
    /// explosion 0.8. The editor exposes this as the "Shake" amount on
    /// event rows; gameplay code calls it from collision / damage hooks.
    pub fn add_trauma(&mut self, amount: f32) {
        if !amount.is_finite() {
            return;
        }
        self.trauma = (self.trauma + amount).clamp(0.0, 1.0);
    }

    /// Deterministic shake offset at the current time, in world units.
    /// Magnitude scales with `trauma^2` (small shakes stay subtle) and
    /// the direction is a hash of (camera id, time) so replays match.
    fn shake_offset(&self) -> (f32, f32) {
        if self.trauma <= 0.0 || !self.time.is_finite() {
            return (0.0, 0.0);
        }
        let mag = self.trauma * self.trauma * 12.0;
        let seed = self
            .id
            .bytes()
            .fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
        let phase_time = self.time.rem_euclid(SHAKE_TIME_PERIOD);
        let t = phase_time * 47.0 + seed as f32 * 0.013;
        // Cheap deterministic pseudo-noise from blended sine frequencies.
        let ox = (t.sin() * 0.7 + (t * 1.7).sin() * 0.3) * mag;
        let oy = ((t * 1.3 + 1.7).sin() * 0.7 + (t * 2.3).sin() * 0.3) * mag;
        (ox, oy)
    }

    /// Advance the camera by `dt` seconds and return the view transform.
    ///
    /// `target` is the current world position of `target_id` (looked up by
    /// the caller — this crate never touches the scene). `None` means the
    /// target is absent this frame; Follow then holds position.
    /// Non-finite or non-positive `dt` is treated as zero.
    ///
    /// - Follow / Zoom with a target: exponential smoothing toward it,
    ///   `pos += (target - pos) * (1 - exp(-smoothing * dt))`.
    /// - Zoom always interpolates toward `zoom_target` at `zoom_speed`.
    /// - Trauma decays linearly at `trauma_decay` per second.
    pub fn update(&mut self, dt: f32, target: Option<(f32, f32)>) -> ViewTransform {
        let dt = if dt.is_finite() && dt > 0.0 { dt } else { 0.0 };
        if dt > 0.0 {
            self.time += dt;
        }
        if !self.time.is_finite() {
            self.time = 0.0;
        }
        // Camera fields are public and can be changed by editor controls or
        // runtime code without going through a validating constructor.
        if !self.position.0.is_finite() {
            self.position.0 = 0.0;
        }
        if !self.position.1.is_finite() {
            self.position.1 = 0.0;
        }
        if !self.zoom.is_finite() {
            self.zoom = 1.0;
        }
        if !self.zoom_target.is_finite() {
            self.zoom_target = self.zoom;
        }
        // Follow.
        if matches!(self.mode, CameraMode::Follow | CameraMode::Zoom) {
            if let Some((tx, ty)) = target.filter(|(x, y)| x.is_finite() && y.is_finite()) {
                let smoothing = if self.smoothing.is_finite() {
                    self.smoothing.max(0.0)
                } else {
                    0.0
                };
                let k = if dt > 0.0 {
                    1.0 - (-smoothing * dt).exp()
                } else {
                    0.0
                };
                // A convex blend avoids overflowing the intermediate
                // `(target - position)` for large, opposite-sign values.
                let keep = 1.0 - k;
                self.position.0 = self.position.0 * keep + tx * k;
                self.position.1 = self.position.1 * keep + ty * k;
            }
        }
        // Zoom interpolation (all modes: a Fixed camera can still zoom).
        let zoom_speed = if self.zoom_speed.is_finite() {
            self.zoom_speed.max(0.0)
        } else {
            0.0
        };
        let kz = if dt > 0.0 {
            1.0 - (-zoom_speed * dt).exp()
        } else {
            0.0
        };
        self.zoom = self.zoom * (1.0 - kz) + self.zoom_target * kz;
        // Shake decay.
        // Negative/non-finite decay is not energy gain. Sanitize trauma even
        // on a zero-dt update so shake output can never inherit a NaN.
        let decay = if self.trauma_decay.is_finite() {
            self.trauma_decay.max(0.0)
        } else {
            0.0
        };
        let trauma = if self.trauma.is_finite() {
            self.trauma.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.trauma = if dt > 0.0 {
            (trauma - decay * dt).clamp(0.0, 1.0)
        } else {
            trauma
        };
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

/// The result of one [`Camera::update`]: plain data for a future renderer
/// integration to map into a view. This crate does not currently build a
/// view matrix or connect the transform to the scene/3D renderer.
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
#[serde(try_from = "SplitScreenRaw")]
pub struct SplitScreen {
    layout: SplitScreenLayout,
    cameras: Vec<Camera>,
    /// The full frame (screen) these cameras tile.
    frame: Rect,
}

#[derive(Deserialize)]
struct SplitScreenRaw {
    layout: SplitScreenLayout,
    cameras: Vec<Camera>,
    frame: Rect,
}

impl TryFrom<SplitScreenRaw> for SplitScreen {
    type Error = CameraError;

    fn try_from(raw: SplitScreenRaw) -> Result<Self, Self::Error> {
        if !(2..=4).contains(&raw.cameras.len()) {
            return Err(CameraError::BadCameraCount(raw.cameras.len()));
        }
        let mut split = Self {
            layout: raw.layout,
            cameras: raw.cameras,
            frame: raw.frame,
        };
        split.assign_viewports();
        Ok(split)
    }
}

impl SplitScreen {
    /// Current arrangement used to tile the frame.
    pub fn layout(&self) -> SplitScreenLayout {
        self.layout
    }

    /// Full frame tiled by the cameras.
    pub fn frame(&self) -> Rect {
        self.frame
    }

    /// Change the arrangement and immediately recompute camera viewports.
    pub fn set_layout(&mut self, layout: SplitScreenLayout) {
        self.layout = layout;
        self.assign_viewports();
    }

    /// Change the frame and immediately recompute camera viewports.
    pub fn set_frame(&mut self, frame: Rect) {
        self.frame = frame;
        self.assign_viewports();
    }

    /// Create a split-screen set. Fails unless there are 2–4 cameras.
    pub fn new(
        layout: SplitScreenLayout,
        cameras: Vec<Camera>,
        frame: Rect,
    ) -> Result<Self, CameraError> {
        if cameras.len() < 2 || cameras.len() > 4 {
            return Err(CameraError::BadCameraCount(cameras.len()));
        }
        let mut s = Self {
            layout,
            cameras,
            frame,
        };
        s.assign_viewports();
        Ok(s)
    }

    /// Viewport rects for each camera, in camera order. They tile `frame`
    /// exactly: no overlaps, no gaps (the last rect in each row/column
    /// absorbs any float remainder).
    pub fn viewports(&self) -> Vec<Rect> {
        self.cameras.iter().map(|c| c.viewport).collect()
    }

    /// Cameras in player order. The slice is read-only so the 2–4 camera invariant cannot be bypassed.
    pub fn cameras(&self) -> &[Camera] {
        &self.cameras
    }

    /// Replace the camera set while preserving the 2–4 camera invariant.
    pub fn set_cameras(&mut self, cameras: Vec<Camera>) -> Result<(), CameraError> {
        if !(2..=4).contains(&cameras.len()) {
            return Err(CameraError::BadCameraCount(cameras.len()));
        }
        self.cameras = cameras;
        self.assign_viewports();
        Ok(())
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
                        let w = if col == cols_in_row - 1 {
                            f.x + f.w - x
                        } else {
                            w
                        };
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
        assert!(
            cam2.position.0 > 50.0 && cam2.position.0 < 100.0,
            "x={}",
            cam2.position.0
        );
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
        assert!(
            t0.shake_x != 0.0 || t0.shake_y != 0.0,
            "shake should be active at trauma ~0.95"
        );
        // After 1s of decay trauma hits 0 and shake is exactly zero.
        for _ in 0..20 {
            cam.update(0.05, None);
        }
        assert_eq!(cam.trauma, 0.0);
        let t = cam.update(0.05, None);
        assert_eq!((t.shake_x, t.shake_y), (0.0, 0.0));
    }

    #[test]
    fn negative_trauma_decay_does_not_increase_trauma() {
        let mut cam = Camera::new("negative-decay");
        cam.trauma = 0.5;
        cam.trauma_decay = -1.0;

        cam.update(1.0, None);

        assert_eq!(cam.trauma, 0.5);
        assert!((0.0..=1.0).contains(&cam.trauma));
    }

    #[test]
    fn non_finite_trauma_is_reset_to_zero_during_update() {
        let mut cam = Camera::new("nan-trauma");
        cam.trauma = f32::NAN;

        cam.update(1.0, None);

        assert_eq!(cam.trauma, 0.0);
    }

    #[test]
    fn invalid_follow_state_and_targets_cannot_poison_view() {
        let mut cam = Camera::new("invalid-follow");
        cam.position = (10.0, -4.0);
        cam.smoothing = f32::NAN;

        let unchanged = cam.update(1.0, Some((100.0, 50.0)));
        assert_eq!((unchanged.center_x, unchanged.center_y), (10.0, -4.0));
        assert!(unchanged.center_x.is_finite() && unchanged.center_y.is_finite());

        cam.smoothing = 5.0;
        let invalid_target = cam.update(1.0, Some((f32::NAN, f32::INFINITY)));
        assert_eq!(
            (invalid_target.center_x, invalid_target.center_y),
            (10.0, -4.0)
        );

        cam.position = (f32::NAN, f32::INFINITY);
        let recovered = cam.update(0.0, None);
        assert_eq!((recovered.center_x, recovered.center_y), (0.0, 0.0));
        assert!(recovered.center_x.is_finite() && recovered.center_y.is_finite());
    }

    #[test]
    fn invalid_zoom_and_trauma_values_do_not_escape_update() {
        let mut cam = Camera::new("invalid-zoom");
        cam.zoom = 1.5;
        cam.zoom_target = f32::NAN;
        cam.zoom_speed = f32::INFINITY;
        cam.trauma = f32::NAN;

        let transform = cam.update(0.5, None);

        assert_eq!(transform.zoom, 1.5);
        assert_eq!(cam.zoom_target, 1.5);
        assert_eq!(cam.trauma, 0.0);
        assert!(transform.zoom.is_finite());
        assert!(transform.shake_x.is_finite() && transform.shake_y.is_finite());

        cam.zoom_target = 2.0;
        cam.zoom_speed = 4.0;
        let recovered = cam.update(0.5, None);
        assert!(recovered.zoom > 1.5 && recovered.zoom <= 2.0);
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

    #[test]
    fn non_finite_trauma_addition_does_not_contaminate_shake() {
        let mut cam = Camera::new("nan-trauma");
        cam.add_trauma(f32::NAN);

        let transform = cam.update(0.0, None);
        assert!(cam.trauma.is_finite());
        assert!((0.0..=1.0).contains(&cam.trauma));
        assert!(transform.shake_x.is_finite());
        assert!(transform.shake_y.is_finite());
    }

    fn assert_tiles_frame(rects: &[Rect], frame: Rect) {
        // No overlaps.
        for i in 0..rects.len() {
            for j in i + 1..rects.len() {
                assert!(
                    !rects[i].overlaps(&rects[j]),
                    "rects {i} and {j} overlap: {:?} vs {:?}",
                    rects[i],
                    rects[j]
                );
            }
        }
        // Areas sum to the frame area (no gaps, no overflow).
        let total: f32 = rects.iter().map(|r| r.area()).sum();
        assert!(
            approx(total, frame.area(), 0.5),
            "total area {total} != frame {}",
            frame.area()
        );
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
        for layout in [
            SplitScreenLayout::Horizontal,
            SplitScreenLayout::Vertical,
            SplitScreenLayout::Grid,
        ] {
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
        assert_eq!(
            ss.viewports(),
            vec![
                Rect::new(0.0, 0.0, 640.0, 720.0),
                Rect::new(640.0, 0.0, 640.0, 720.0)
            ]
        );
        // Vertical 2-way: two 360-tall rows.
        let cams: Vec<Camera> = (0..2).map(|i| Camera::new(format!("p{i}"))).collect();
        let ss = SplitScreen::new(SplitScreenLayout::Vertical, cams, frame).unwrap();
        assert_eq!(
            ss.viewports(),
            vec![
                Rect::new(0.0, 0.0, 1280.0, 360.0),
                Rect::new(0.0, 360.0, 1280.0, 360.0)
            ]
        );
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
    fn changing_layout_recomputes_viewports() {
        let frame = Rect::new(10.0, 20.0, 100.0, 60.0);
        let mut split = SplitScreen::new(
            SplitScreenLayout::Horizontal,
            vec![Camera::new("p0"), Camera::new("p1")],
            frame,
        )
        .unwrap();
        split.set_layout(SplitScreenLayout::Vertical);
        assert_eq!(split.layout(), SplitScreenLayout::Vertical);
        assert_eq!(
            split.viewports(),
            vec![
                Rect::new(10.0, 20.0, 100.0, 30.0),
                Rect::new(10.0, 50.0, 100.0, 30.0)
            ]
        );
    }

    #[test]
    fn resizing_frame_recomputes_viewports() {
        let mut split = SplitScreen::new(
            SplitScreenLayout::Horizontal,
            vec![Camera::new("p0"), Camera::new("p1")],
            Rect::new(0.0, 0.0, 100.0, 60.0),
        )
        .unwrap();
        let resized = Rect::new(5.0, 7.0, 180.0, 90.0);
        split.set_frame(resized);
        assert_eq!(split.frame(), resized);
        assert_eq!(
            split.viewports(),
            vec![
                Rect::new(5.0, 7.0, 90.0, 90.0),
                Rect::new(95.0, 7.0, 90.0, 90.0)
            ]
        );
    }

    #[test]
    fn split_screen_deserialization_recomputes_inconsistent_camera_rectangles() {
        let split = SplitScreen::new(
            SplitScreenLayout::Vertical,
            vec![Camera::new("p0"), Camera::new("p1")],
            Rect::new(10.0, 20.0, 100.0, 80.0),
        )
        .unwrap();
        let mut value = serde_json::to_value(&split).unwrap();
        value["cameras"][0]["viewport"] =
            serde_json::to_value(Rect::new(0.0, 0.0, 1.0, 1.0)).unwrap();
        value["cameras"][1]["viewport"] =
            serde_json::to_value(Rect::new(1.0, 1.0, 2.0, 2.0)).unwrap();

        let restored: SplitScreen = serde_json::from_value(value).unwrap();
        assert_eq!(
            restored.viewports(),
            vec![
                Rect::new(10.0, 20.0, 100.0, 40.0),
                Rect::new(10.0, 60.0, 100.0, 40.0)
            ]
        );
        assert_tiles_frame(&restored.viewports(), restored.frame());
    }

    #[test]
    fn split_screen_rejects_bad_counts() {
        let frame = Rect::new(0.0, 0.0, 1280.0, 720.0);
        assert!(matches!(
            SplitScreen::new(
                SplitScreenLayout::Horizontal,
                vec![Camera::new("only")],
                frame
            ),
            Err(CameraError::BadCameraCount(1))
        ));
        let five: Vec<Camera> = (0..5).map(|i| Camera::new(format!("p{i}"))).collect();
        assert!(matches!(
            SplitScreen::new(SplitScreenLayout::Grid, five, frame),
            Err(CameraError::BadCameraCount(5))
        ));
    }

    #[test]
    fn rect_rejects_non_finite_components_edges_and_serialized_values() {
        assert!(matches!(
            Rect::try_new(f32::NAN, 0.0, 1.0, 1.0),
            Err(CameraError::InvalidRect)
        ));
        assert!(matches!(
            Rect::try_new(0.0, 0.0, f32::INFINITY, 1.0),
            Err(CameraError::InvalidRect)
        ));
        assert!(matches!(
            Rect::try_new(f32::MAX, 0.0, f32::MAX, 1.0),
            Err(CameraError::InvalidRect)
        ));
        assert!(serde_json::from_str::<Rect>(r#"{"x":0.0,"y":0.0,"w":1e39,"h":1.0}"#).is_err());
        assert!(Rect::new(0.0, 0.0, 10.0, 10.0).is_finite());
        let large = Rect::new(0.0, 0.0, f32::MAX, 2.0);
        assert!(large.area().is_infinite());
        assert_eq!(large.checked_area(), None);
    }

    #[test]
    fn split_screen_serde_rejects_invalid_camera_counts() {
        let frame = Rect::new(0.0, 0.0, 1280.0, 720.0);
        let base = SplitScreen::new(
            SplitScreenLayout::Grid,
            vec![Camera::new("p0"), Camera::new("p1")],
            frame,
        )
        .unwrap();
        for count in [0usize, 1, 5] {
            let mut value = serde_json::to_value(&base).unwrap();
            let cameras: Vec<Camera> = (0..count).map(|i| Camera::new(format!("p{i}"))).collect();
            value["cameras"] = serde_json::to_value(cameras).unwrap();
            assert!(
                serde_json::from_value::<SplitScreen>(value).is_err(),
                "count {count}"
            );
        }

        for count in [2usize, 4] {
            let mut value = serde_json::to_value(&base).unwrap();
            let cameras: Vec<Camera> = (0..count).map(|i| Camera::new(format!("p{i}"))).collect();
            value["cameras"] = serde_json::to_value(cameras).unwrap();
            assert_eq!(
                serde_json::from_value::<SplitScreen>(value)
                    .unwrap()
                    .cameras
                    .len(),
                count
            );
        }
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

#[cfg(test)]
mod audit_regressions {
    use super::*;

    #[test]
    fn extreme_delta_time_does_not_contaminate_shake() {
        for dt in [f32::INFINITY, f32::MAX] {
            let mut camera = Camera::new("extreme-dt");
            camera.mode = CameraMode::Shake;
            camera.trauma_decay = 0.0;

            camera.update(dt, None);
            camera.add_trauma(1.0);
            let transform = camera.update(0.0, None);

            assert!(transform.shake_x.is_finite(), "dt={dt}");
            assert!(transform.shake_y.is_finite(), "dt={dt}");
            assert_eq!(camera.trauma, 1.0);
        }
    }

    #[test]
    fn split_screen_camera_mutation_cannot_break_count_invariant() {
        let frame = Rect::new(0.0, 0.0, 1280.0, 720.0);
        let mut split = SplitScreen::new(
            SplitScreenLayout::Horizontal,
            vec![Camera::new("p0"), Camera::new("p1")],
            frame,
        )
        .unwrap();
        assert!(matches!(
            split.set_cameras(vec![]),
            Err(CameraError::BadCameraCount(0))
        ));
        assert_eq!(split.cameras().len(), 2);
        assert_eq!(split.viewports().len(), 2);
    }
}
