//! Poses: position + orientation, and the quaternion math the
//! stereo pipeline needs. Dependency-free (no glam/nalgebra) so
//! the pose math stays testable without a GPU or a runtime.
//!
//! Conventions (OpenXR, right-handed, Y-up, -Z forward):
//!
//! - [`Pose::orientation`] is a quaternion `[x, y, z, w]`.
//! - Euler angles are **radians**, order `Rz * Ry * Rx` — the same
//!   order `renderer::Mat4::rotation_euler` uses for object transforms.
//!   [`crate::scene::head_pose_to_camera_euler`] stores that orientation
//!   on a scene `Camera` object. Standard scene rendering resolves an
//!   explicitly active scene camera, but OpenXR still has no stereo
//!   submitter to render and compose per-eye views.
//! - Matrices are column-major `[f32; 16]`, the layout WGSL
//!   `mat4x4<f32>` expects.

use engine_core::Vec3;

/// A rigid pose: a position in metres plus an orientation
/// quaternion `[x, y, z, w]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pose {
    pub position: [f32; 3],
    pub orientation: [f32; 4],
}

impl Pose {
    pub fn identity() -> Self {
        Self {
            position: [0.0, 0.0, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        }
    }

    pub fn new(position: [f32; 3], orientation: [f32; 4]) -> Self {
        Self {
            position,
            orientation,
        }
        .normalized()
    }

    /// Position + Euler angles (radians, `Rz * Ry * Rx`).
    pub fn from_position_euler(position: [f32; 3], rx: f32, ry: f32, rz: f32) -> Self {
        Self {
            position,
            orientation: quat_from_euler(rx, ry, rz),
        }
    }

    /// True when every component is finite and the quaternion is
    /// (near-)unit length — the validity check a runtime pose
    /// must pass before it is allowed to move the camera.
    pub fn is_valid(&self) -> bool {
        self.position.iter().all(|c| c.is_finite())
            && self.orientation.iter().all(|c| c.is_finite())
            && (quat_norm_sq(self.orientation) - 1.0).abs() < 1e-3
    }

    /// Return the pose with a unit-length quaternion (no-op when
    /// the quaternion is already unit, or zero — a zero quaternion
    /// becomes identity rather than NaN).
    pub fn normalized(self) -> Self {
        let n2 = quat_norm_sq(self.orientation);
        if n2 <= 1e-12 || (n2 - 1.0).abs() < 1e-12 {
            if n2 <= 1e-12 {
                return Self {
                    position: self.position,
                    orientation: [0.0, 0.0, 0.0, 1.0],
                };
            }
            return self;
        }
        let n = n2.sqrt();
        let o = self.orientation;
        Self {
            position: self.position,
            orientation: [o[0] / n, o[1] / n, o[2] / n, o[3] / n],
        }
    }

    /// `self * other`: apply `other` first, then `self`
    /// (parent * child composition, OpenXR space semantics).
    pub fn compose(&self, other: &Pose) -> Pose {
        Pose {
            position: add3(
                self.position,
                quat_rotate_vec(self.orientation, other.position),
            ),
            orientation: quat_mul(self.orientation, other.orientation),
        }
        .normalized()
    }

    /// Inverse rigid transform.
    pub fn inverse(&self) -> Pose {
        let q_inv = quat_conjugate(self.orientation);
        Pose {
            position: quat_rotate_vec(q_inv, neg3(self.position)),
            orientation: q_inv,
        }
    }

    /// Rotate a direction vector by this pose's orientation.
    pub fn rotate_vec(&self, v: [f32; 3]) -> [f32; 3] {
        quat_rotate_vec(self.orientation, v)
    }

    /// Transform a point by this pose (rotate then translate).
    pub fn transform_point(&self, p: [f32; 3]) -> [f32; 3] {
        add3(self.position, quat_rotate_vec(self.orientation, p))
    }

    /// The head's right axis (+X rotated by the orientation) —
    /// the axis the two eye poses are offset along.
    pub fn right_axis(&self) -> [f32; 3] {
        quat_rotate_vec(self.orientation, [1.0, 0.0, 0.0])
    }

    /// The head's forward axis (-Z rotated by the orientation).
    pub fn forward_axis(&self) -> [f32; 3] {
        quat_rotate_vec(self.orientation, [0.0, 0.0, -1.0])
    }

    /// Euler angles (radians, `Rz * Ry * Rx`) of this orientation.
    pub fn to_euler(&self) -> [f32; 3] {
        quat_to_euler(self.orientation)
    }

    /// Column-major 4x4 model matrix (rotation + translation).
    pub fn to_matrix(&self) -> [f32; 16] {
        let r = quat_to_matrix3(self.orientation);
        let p = self.position;
        [
            r[0], r[1], r[2], 0.0, //
            r[3], r[4], r[5], 0.0, //
            r[6], r[7], r[8], 0.0, //
            p[0], p[1], p[2], 1.0,
        ]
    }

    /// Column-major 4x4 **view** matrix: the inverse of
    /// [`Pose::to_matrix`] — what the renderer multiplies the
    /// scene by to render from this pose.
    pub fn to_view_matrix(&self) -> [f32; 16] {
        // R^T in the rotation block, -R^T * p in the translation.
        let r = quat_to_matrix3(self.orientation);
        // r is column-major 3x3: r[col*3+row]. Transpose swaps.
        let rt = [r[0], r[3], r[6], r[1], r[4], r[7], r[2], r[5], r[8]];
        let p = self.position;
        let tx = -(rt[0] * p[0] + rt[3] * p[1] + rt[6] * p[2]);
        let ty = -(rt[1] * p[0] + rt[4] * p[1] + rt[7] * p[2]);
        let tz = -(rt[2] * p[0] + rt[5] * p[1] + rt[8] * p[2]);
        [
            rt[0], rt[1], rt[2], 0.0, //
            rt[3], rt[4], rt[5], 0.0, //
            rt[6], rt[7], rt[8], 0.0, //
            tx, ty, tz, 1.0,
        ]
    }

    /// Position as the engine's `Vec3`.
    pub fn position_vec3(&self) -> Vec3 {
        Vec3::new(self.position[0], self.position[1], self.position[2])
    }
}

fn quat_norm_sq(q: [f32; 4]) -> f32 {
    q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]
}

fn add3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn neg3(a: [f32; 3]) -> [f32; 3] {
    [-a[0], -a[1], -a[2]]
}

/// Hamilton product `a * b` (apply `b` first, then `a`).
/// Quaternions are `[x, y, z, w]`.
pub fn quat_mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let (ax, ay, az, aw) = (a[0], a[1], a[2], a[3]);
    let (bx, by, bz, bw) = (b[0], b[1], b[2], b[3]);
    [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ]
}

pub fn quat_conjugate(q: [f32; 4]) -> [f32; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

/// Rotate `v` by unit quaternion `q`: `q * v * q^-1`.
pub fn quat_rotate_vec(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let r = quat_to_matrix3(q);
    [
        r[0] * v[0] + r[3] * v[1] + r[6] * v[2],
        r[1] * v[0] + r[4] * v[1] + r[7] * v[2],
        r[2] * v[0] + r[5] * v[1] + r[8] * v[2],
    ]
}

/// Quaternion from Euler angles (radians), rotation `Rz * Ry * Rx`.
pub fn quat_from_euler(rx: f32, ry: f32, rz: f32) -> [f32; 4] {
    let (sx, cx) = (rx * 0.5).sin_cos();
    let (sy, cy) = (ry * 0.5).sin_cos();
    let (sz, cz) = (rz * 0.5).sin_cos();
    let qx = [sx, 0.0, 0.0, cx];
    let qy = [0.0, sy, 0.0, cy];
    let qz = [0.0, 0.0, sz, cz];
    quat_mul(qz, quat_mul(qy, qx))
}

/// Quaternion from an axis (need not be unit) + angle in radians.
pub fn quat_from_axis_angle(axis: [f32; 3], angle_rad: f32) -> [f32; 4] {
    let len = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2]).sqrt();
    if len <= 1e-12 {
        return [0.0, 0.0, 0.0, 1.0];
    }
    let (s, c) = (angle_rad * 0.5).sin_cos();
    [axis[0] / len * s, axis[1] / len * s, axis[2] / len * s, c]
}

/// Euler angles (radians, `Rz * Ry * Rx`) from a unit quaternion.
/// Gimbal lock (|pitch| ≈ 90°): roll is reported as 0 and yaw
/// absorbs the remaining rotation, as in the standard extraction.
pub fn quat_to_euler(q: [f32; 4]) -> [f32; 3] {
    let r = quat_to_matrix3(q);
    // Column-major r[col*3+row]; R[row][col] = r[col*3+row].
    // R = Rz*Ry*Rx gives R[2][0] = -sin(ry).
    let sy = (-r[2]).clamp(-1.0, 1.0);
    let ry = sy.asin();
    if r[2].abs() < 0.999_999 {
        // rx = atan2(R[2][1], R[2][2]), rz = atan2(R[1][0], R[0][0])
        let rx = r[5].atan2(r[8]);
        let rz = r[1].atan2(r[0]);
        [rx, ry, rz]
    } else {
        // Gimbal lock: R[2][1] and R[2][2] are ~0.
        let rz = (-r[3]).atan2(r[4]);
        [0.0, ry, rz]
    }
}

/// Column-major 3x3 rotation matrix from a unit quaternion.
pub fn quat_to_matrix3(q: [f32; 4]) -> [f32; 9] {
    let (x, y, z, w) = (q[0], q[1], q[2], q[3]);
    let (xx, yy, zz) = (x * x, y * y, z * z);
    let (xy, xz, yz) = (x * y, x * z, y * z);
    let (wx, wy, wz) = (w * x, w * y, w * z);
    [
        1.0 - 2.0 * (yy + zz),
        2.0 * (xy + wz),
        2.0 * (xz - wy),
        2.0 * (xy - wz),
        1.0 - 2.0 * (xx + zz),
        2.0 * (yz + wx),
        2.0 * (xz + wy),
        2.0 * (yz - wx),
        1.0 - 2.0 * (xx + yy),
    ]
}

/// Multiply a column-major 4x4 matrix by a point (w = 1) and do
/// the perspective divide. Test helper — the same math the
/// renderer applies on the GPU.
pub fn mat4_mul_point(m: [f32; 16], p: [f32; 3]) -> [f32; 3] {
    let x = m[0] * p[0] + m[4] * p[1] + m[8] * p[2] + m[12];
    let y = m[1] * p[0] + m[5] * p[1] + m[9] * p[2] + m[13];
    let z = m[2] * p[0] + m[6] * p[1] + m[10] * p[2] + m[14];
    let w = m[3] * p[0] + m[7] * p[1] + m[11] * p[2] + m[15];
    if w.abs() < 1e-12 {
        [x, y, z]
    } else {
        [x / w, y / w, z / w]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-5
    }

    #[test]
    fn identity_pose_is_valid_and_round_trips() {
        let p = Pose::identity();
        assert!(p.is_valid());
        assert_eq!(p.to_euler(), [0.0, 0.0, 0.0]);
        assert_eq!(p.to_matrix(), Pose::identity().to_matrix());
        assert_eq!(p.to_view_matrix(), Pose::identity().to_matrix());
    }

    #[test]
    fn euler_quat_round_trip_matches_renderer_order() {
        // R = Rz*Ry*Rx: a 90-degree yaw (about Y) turns -Z into -X.
        let p = Pose::from_position_euler([0.0, 0.0, 0.0], 0.0, std::f32::consts::FRAC_PI_2, 0.0);
        let fwd = p.forward_axis();
        assert!(approx(fwd[0], -1.0) && approx(fwd[1], 0.0) && approx(fwd[2], 0.0));
        // And back: euler -> quat -> euler is the identity.
        for (rx, ry, rz) in [(0.3, -0.5, 0.9), (-1.2, 0.4, 0.1), (0.0, 0.0, 2.0)] {
            let e = quat_to_euler(quat_from_euler(rx, ry, rz));
            assert!(approx(e[0], rx) && approx(e[1], ry) && approx(e[2], rz));
        }
    }

    #[test]
    fn yaw_90_turns_right_axis_to_minus_z() {
        // Ry(+90°): +X -> -Z (right-hand rule about +Y).
        let p = Pose::from_position_euler([0.0, 0.0, 0.0], 0.0, std::f32::consts::FRAC_PI_2, 0.0);
        let right = p.right_axis();
        assert!(approx(right[0], 0.0) && approx(right[1], 0.0) && approx(right[2], -1.0));
    }

    #[test]
    fn view_matrix_is_inverse_of_model_matrix() {
        let p = Pose::from_position_euler([1.0, 2.0, 3.0], 0.4, -0.7, 0.2);
        let model = p.to_matrix();
        let view = p.to_view_matrix();
        // view * model applied to the pose position lands at origin.
        let at_origin = mat4_mul_point(view, p.position);
        assert!(
            approx(at_origin[0], 0.0) && approx(at_origin[1], 0.0) && approx(at_origin[2], 0.0)
        );
        // A point 1 m in front of the head is at z = -1 in view space.
        let ahead = p.transform_point([0.0, 0.0, -1.0]);
        let in_view = mat4_mul_point(view, ahead);
        assert!(approx(in_view[0], 0.0) && approx(in_view[1], 0.0) && approx(in_view[2], -1.0));
        let _ = model;
    }

    #[test]
    fn compose_and_inverse_cancel() {
        let a = Pose::from_position_euler([1.0, 0.0, 0.0], 0.0, 0.5, 0.0);
        let b = Pose::from_position_euler([0.0, 2.0, 0.0], 0.3, 0.0, 0.0);
        let c = a.compose(&b);
        let back = c.compose(&b.inverse()).compose(&a.inverse());
        assert!(approx(back.position[0], 0.0) && approx(back.position[1], 0.0));
        assert!(approx(back.orientation[3], 1.0));
    }

    #[test]
    fn invalid_poses_are_rejected() {
        let nan = Pose {
            position: [f32::NAN, 0.0, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        assert!(!nan.is_valid());
        let short = Pose {
            position: [0.0; 3],
            orientation: [0.0, 0.0, 0.0, 0.5],
        };
        assert!(!short.is_valid());
        // A zero quaternion normalizes to identity instead of NaN.
        let zero = Pose {
            position: [0.0; 3],
            orientation: [0.0; 4],
        }
        .normalized();
        assert_eq!(zero.orientation, [0.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn axis_angle_yaw_matches_euler_yaw() {
        let a = quat_from_axis_angle([0.0, 1.0, 0.0], 1.0);
        let b = quat_from_euler(0.0, 1.0, 0.0);
        for i in 0..4 {
            assert!(approx(a[i], b[i]));
        }
    }
}
