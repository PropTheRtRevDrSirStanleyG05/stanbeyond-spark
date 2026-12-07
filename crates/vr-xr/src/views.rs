//! Per-eye (stereo) views: the head pose split into two eye
//! poses plus the asymmetric projection matrix each eye needs.
//!
//! The renderer draws the scene twice per frame — once per eye —
//! using each [`EyeView`]'s view matrix (from the eye pose) and
//! projection matrix. The projection follows the OpenXR spec
//! formula in **Vulkan clip space** (depth 0..1, Y-down NDC),
//! which is what wgpu expects — the renderer is wgpu with the
//! Vulkan backend preferred, so this is the projection the
//! stereo submitter hands the GPU.

use crate::pose::Pose;

/// Which eye a view belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Eye {
    Left,
    Right,
}

impl Eye {
    /// -1 for the left eye, +1 for the right — the sign of the
    /// IPD offset along the head's right axis.
    pub fn ipd_sign(self) -> f32 {
        match self {
            Eye::Left => -1.0,
            Eye::Right => 1.0,
        }
    }
}

/// Asymmetric field of view in radians, as OpenXR reports it:
/// each angle is measured from the view direction, `left` and
/// `down` are negative, `right` and `up` positive. (A symmetric
/// 90° FOV is left = -45°, right = +45°, up = +45°,
/// down = -45°.)
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fov {
    pub left: f32,
    pub right: f32,
    pub up: f32,
    pub down: f32,
}

impl Fov {
    /// Symmetric FOV: `half_angle_rad` on every side (e.g.
    /// 45° gives a 90° field of view).
    pub fn symmetric(half_angle_rad: f32) -> Self {
        Self {
            left: -half_angle_rad,
            right: half_angle_rad,
            up: half_angle_rad,
            down: -half_angle_rad,
        }
    }

    /// The tangent extents the projection matrix is built from.
    pub fn tangents(&self) -> (f32, f32, f32, f32) {
        (
            self.left.tan(),
            self.right.tan(),
            self.up.tan(),
            self.down.tan(),
        )
    }

    /// Horizontal FOV in degrees, for display in the panel.
    pub fn horizontal_deg(&self) -> f32 {
        (self.right - self.left).to_degrees()
    }

    /// Vertical FOV in degrees, for display in the panel.
    pub fn vertical_deg(&self) -> f32 {
        (self.up - self.down).to_degrees()
    }
}

/// One eye's render view: its pose in the reference space, its
/// asymmetric FOV, and the runtime's recommended render size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EyeView {
    pub eye: Eye,
    pub pose: Pose,
    pub fov: Fov,
    pub recommended_width: u32,
    pub recommended_height: u32,
}

impl EyeView {
    /// View matrix for this eye (inverse of the eye pose).
    pub fn view_matrix(&self) -> [f32; 16] {
        self.pose.to_view_matrix()
    }

    /// Projection matrix for this eye (Vulkan clip space).
    pub fn projection_matrix(&self, near: f32, far: f32) -> [f32; 16] {
        projection_matrix_vulkan(self.fov, near, far)
    }

    /// View-projection matrix, in the order the renderer applies
    /// it (projection * view).
    pub fn view_projection_matrix(&self, near: f32, far: f32) -> [f32; 16] {
        mul_mat4(self.projection_matrix(near, far), self.view_matrix())
    }
}

/// The two eye views for one stereo frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StereoViews {
    pub left: EyeView,
    pub right: EyeView,
}

impl StereoViews {
    pub fn eyes(&self) -> [EyeView; 2] {
        [self.left, self.right]
    }
}

/// Split a head pose into two eye views: each eye sits ±IPD/2
/// along the head's right axis, looking where the head looks.
/// `render_size` is the per-eye pixel size (the runtime's
/// recommended view size when known, else a caller default).
pub fn stereo_views(head: &Pose, ipd_m: f32, fov: Fov, render_size: (u32, u32)) -> StereoViews {
    let right = head.right_axis();
    let half = ipd_m * 0.5;
    let left_pose = Pose {
        position: [
            head.position[0] - right[0] * half,
            head.position[1] - right[1] * half,
            head.position[2] - right[2] * half,
        ],
        orientation: head.orientation,
    };
    let right_pose = Pose {
        position: [
            head.position[0] + right[0] * half,
            head.position[1] + right[1] * half,
            head.position[2] + right[2] * half,
        ],
        orientation: head.orientation,
    };
    StereoViews {
        left: EyeView {
            eye: Eye::Left,
            pose: left_pose,
            fov,
            recommended_width: render_size.0,
            recommended_height: render_size.1,
        },
        right: EyeView {
            eye: Eye::Right,
            pose: right_pose,
            fov,
            recommended_width: render_size.0,
            recommended_height: render_size.1,
        },
    }
}

/// OpenXR-spec projection matrix in Vulkan clip space
/// (NDC depth 0..1, Y-down), column-major `[f32; 16]`.
///
/// With a symmetric 90° FOV, near 0.1, far 100:
/// `m[0] = 1`, `m[5] = -1`, `m[10] = -far/(far-near)`,
/// `m[11] = -1`, `m[14] = -(far*near)/(far-near)`. A point on
/// the near plane maps to NDC z = 0 and on the far plane to
/// z = 1 — both are pinned by tests below.
pub fn projection_matrix_vulkan(fov: Fov, near: f32, far: f32) -> [f32; 16] {
    debug_assert!(near > 0.0 && far > near, "near must be > 0 and far > near");
    let (tan_left, tan_right, tan_up, tan_down) = fov.tangents();
    let tan_width = tan_right - tan_left;
    // Vulkan clip space is Y-down; the OpenXR helper uses down - up.
    let tan_height = tan_down - tan_up;
    let mut m = [0.0f32; 16];
    m[0] = 2.0 / tan_width;
    m[5] = 2.0 / tan_height;
    m[8] = (tan_right + tan_left) / tan_width;
    m[9] = (tan_up + tan_down) / tan_height;
    m[10] = -far / (far - near);
    m[11] = -1.0;
    m[14] = -(far * near) / (far - near);
    m
}

/// Column-major 4x4 multiply: `a * b`.
pub fn mul_mat4(a: [f32; 16], b: [f32; 16]) -> [f32; 16] {
    let mut out = [0.0f32; 16];
    for col in 0..4 {
        for row in 0..4 {
            let mut sum = 0.0;
            for k in 0..4 {
                sum += a[k * 4 + row] * b[col * 4 + k];
            }
            out[col * 4 + row] = sum;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pose::mat4_mul_point;

    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-5
    }

    #[test]
    fn symmetric_90deg_projection_has_known_entries() {
        let fov = Fov::symmetric(std::f32::consts::FRAC_PI_4);
        let m = projection_matrix_vulkan(fov, 0.1, 100.0);
        assert!(approx(m[0], 1.0));
        assert!(approx(m[5], -1.0));
        assert!(approx(m[8], 0.0));
        assert!(approx(m[9], 0.0));
        assert!(approx(m[10], -100.0 / 99.9));
        assert!(approx(m[11], -1.0));
        assert!(approx(m[14], -10.0 / 99.9));
        assert!(approx(m[15], 0.0));
    }

    #[test]
    fn projection_maps_near_plane_to_zero_and_far_to_one() {
        let fov = Fov::symmetric(std::f32::consts::FRAC_PI_4);
        let m = projection_matrix_vulkan(fov, 0.1, 100.0);
        // Points straight ahead on the near / far planes.
        let near = mat4_mul_point(m, [0.0, 0.0, -0.1]);
        let far = mat4_mul_point(m, [0.0, 0.0, -100.0]);
        assert!(approx(near[2], 0.0), "near z = {}", near[2]);
        assert!(approx(far[2], 1.0), "far z = {}", far[2]);
        // A point 1 m ahead, centred, lands at NDC (0, 0).
        let mid = mat4_mul_point(m, [0.0, 0.0, -1.0]);
        assert!(approx(mid[0], 0.0) && approx(mid[1], 0.0));
    }

    #[test]
    fn asymmetric_fov_shifts_the_optical_axis() {
        // Wider on the right than the left: m[8] > 0.
        let fov = Fov {
            left: -0.5,
            right: 0.9,
            up: 0.7,
            down: -0.3,
        };
        let m = projection_matrix_vulkan(fov, 0.1, 100.0);
        assert!(m[8] > 0.0);
        assert!(approx(m[0], 2.0 / (0.9f32.tan() - (-0.5f32).tan())));
        let tan_up = 0.7f32.tan();
        let tan_down = (-0.3f32).tan();
        assert!(approx(m[5], 2.0 / (tan_down - tan_up)));
        assert!(approx(m[9], (tan_up + tan_down) / (tan_down - tan_up)));
        let upper = mat4_mul_point(m, [0.0, tan_up, -1.0]);
        let lower = mat4_mul_point(m, [0.0, tan_down, -1.0]);
        assert!(
            approx(upper[1], -1.0),
            "upper FOV edge maps to {}",
            upper[1]
        );
        assert!(approx(lower[1], 1.0), "lower FOV edge maps to {}", lower[1]);
    }

    #[test]
    fn eye_poses_are_ipd_apart_along_head_right() {
        let head = Pose::identity();
        let views = stereo_views(&head, 0.064, Fov::symmetric(0.8), (1024, 1024));
        // Identity head: right axis is +X, so eyes sit at x = ±0.032.
        assert!(approx(views.left.pose.position[0], -0.032));
        assert!(approx(views.right.pose.position[0], 0.032));
        assert!(approx(views.left.pose.position[1], 0.0));
        assert_eq!(views.left.eye, Eye::Left);
        assert_eq!(views.right.eye, Eye::Right);
        // Distance between the eyes is exactly the IPD.
        let dx = views.right.pose.position[0] - views.left.pose.position[0];
        assert!(approx(dx, 0.064));
    }

    #[test]
    fn eye_offset_follows_head_yaw() {
        // Head yawed 90° about Y: right axis is -Z (Ry(+90°) maps
        // +X to -Z), so the eyes separate along Z: left at +0.032,
        // right at -0.032.
        let head =
            Pose::from_position_euler([0.0, 1.6, 0.0], 0.0, std::f32::consts::FRAC_PI_2, 0.0);
        let views = stereo_views(&head, 0.064, Fov::symmetric(0.8), (1024, 1024));
        assert!(approx(views.left.pose.position[0], 0.0));
        assert!(approx(views.left.pose.position[2], 0.032));
        assert!(approx(views.right.pose.position[2], -0.032));
        // Both eyes still look where the head looks (forward -X).
        assert!(approx(views.left.pose.forward_axis()[0], -1.0));
    }

    #[test]
    fn eye_view_projection_matches_standalone_projection() {
        let head = Pose::identity();
        let views = stereo_views(&head, 0.063, Fov::symmetric(0.8), (512, 512));
        let via_eye = views.left.projection_matrix(0.05, 1000.0);
        let direct = projection_matrix_vulkan(Fov::symmetric(0.8), 0.05, 1000.0);
        assert_eq!(via_eye, direct);
    }
}
