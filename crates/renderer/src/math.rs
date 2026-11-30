//! Minimal column-major 4x4 matrix math for the renderer.
//!
//! Deliberately dependency-free: the renderer only needs TRS model
//! matrices, a look-at view matrix and a perspective projection.

/// Column-major 4x4 matrix, stored as 16 f32 in column-major order
/// (the layout WGSL `mat4x4<f32>` expects).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mat4(pub [f32; 16]);

impl Mat4 {
    pub fn identity() -> Self {
        let mut m = [0.0; 16];
        m[0] = 1.0;
        m[5] = 1.0;
        m[10] = 1.0;
        m[15] = 1.0;
        Self(m)
    }

    pub fn translation(x: f32, y: f32, z: f32) -> Self {
        let mut m = Self::identity();
        m.0[12] = x;
        m.0[13] = y;
        m.0[14] = z;
        m
    }

    pub fn scale(x: f32, y: f32, z: f32) -> Self {
        let mut m = Self::identity();
        m.0[0] = x;
        m.0[5] = y;
        m.0[10] = z;
        m
    }

    fn rotation_x(a: f32) -> Self {
        let (s, c) = a.sin_cos();
        let mut m = Self::identity();
        m.0[5] = c;
        m.0[6] = s;
        m.0[9] = -s;
        m.0[10] = c;
        m
    }

    fn rotation_y(a: f32) -> Self {
        let (s, c) = a.sin_cos();
        let mut m = Self::identity();
        m.0[0] = c;
        m.0[2] = -s;
        m.0[8] = s;
        m.0[10] = c;
        m
    }

    fn rotation_z(a: f32) -> Self {
        let (s, c) = a.sin_cos();
        let mut m = Self::identity();
        m.0[0] = c;
        m.0[1] = s;
        m.0[4] = -s;
        m.0[5] = c;
        m
    }

    /// Euler rotation, applied Z then Y then X (intrinsic XYZ order).
    pub fn rotation_euler(rx: f32, ry: f32, rz: f32) -> Self {
        Self::rotation_z(rz)
            .mul(&Self::rotation_y(ry))
            .mul(&Self::rotation_x(rx))
    }

    /// Model matrix: T * R * S.
    pub fn trs(
        px: f32,
        py: f32,
        pz: f32,
        rx: f32,
        ry: f32,
        rz: f32,
        sx: f32,
        sy: f32,
        sz: f32,
    ) -> Self {
        Self::translation(px, py, pz)
            .mul(&Self::rotation_euler(rx, ry, rz))
            .mul(&Self::scale(sx, sy, sz))
    }

    /// Inverse-transpose of the upper-left 3x3 transform, packed as
    /// three padded columns for WGSL vertex attributes. A singular or
    /// non-finite transform, or an inverse that cannot be represented
    /// in `f32`, falls back to identity rather than emitting NaN normals.
    pub fn normal_matrix(&self) -> [[f32; 4]; 3] {
        let m = &self.0;
        // `f32` cofactors/determinants overflow for ordinary finite
        // transforms such as a uniform 1e20 scale. Widen before
        // multiplying so the fallback is reserved for truly singular,
        // non-finite, or unrepresentable inverse matrices.
        let a = [m[0] as f64, m[1] as f64, m[2] as f64];
        let b = [m[4] as f64, m[5] as f64, m[6] as f64];
        let c = [m[8] as f64, m[9] as f64, m[10] as f64];
        let c0 = cross_f64(b, c);
        let c1 = cross_f64(c, a);
        let c2 = cross_f64(a, b);
        let determinant = dot_f64(a, c0);
        if !determinant.is_finite() || determinant == 0.0 {
            return [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
            ];
        }
        let normal_matrix = [
            [
                (c0[0] / determinant) as f32,
                (c0[1] / determinant) as f32,
                (c0[2] / determinant) as f32,
                0.0,
            ],
            [
                (c1[0] / determinant) as f32,
                (c1[1] / determinant) as f32,
                (c1[2] / determinant) as f32,
                0.0,
            ],
            [
                (c2[0] / determinant) as f32,
                (c2[1] / determinant) as f32,
                (c2[2] / determinant) as f32,
                0.0,
            ],
        ];
        if normal_matrix
            .iter()
            .flatten()
            .any(|value| !value.is_finite())
        {
            return [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
            ];
        }
        normal_matrix
    }

    pub fn mul(&self, other: &Self) -> Self {
        let a = &self.0;
        let b = &other.0;
        let mut out = [0.0; 16];
        // out[col * 4 + row] = sum_k a[k * 4 + row] * b[col * 4 + k]
        for col in 0..4 {
            for row in 0..4 {
                let mut sum = 0.0;
                for k in 0..4 {
                    sum += a[k * 4 + row] * b[col * 4 + k];
                }
                out[col * 4 + row] = sum;
            }
        }
        Self(out)
    }

    /// Rotate a direction vector by this matrix's rotation part
    /// (ignores translation; does not renormalize).
    pub fn rotate_vector(&self, v: [f32; 3]) -> [f32; 3] {
        let m = &self.0;
        [
            m[0] * v[0] + m[4] * v[1] + m[8] * v[2],
            m[1] * v[0] + m[5] * v[1] + m[9] * v[2],
            m[2] * v[0] + m[6] * v[1] + m[10] * v[2],
        ]
    }

    /// Orthographic projection for screen-space UI (y-down pixel
    /// coords): `left`/`right`/`top`/`bottom` are pixel edges, so
    /// (left, top) maps to NDC (-1, +1) and (right, bottom) to
    /// (+1, -1). Depth maps near..far to 0..1.
    pub fn orthographic(left: f32, right: f32, top: f32, bottom: f32, near: f32, far: f32) -> Self {
        let mut m = [0.0; 16];
        m[0] = 2.0 / (right - left);
        m[5] = 2.0 / (top - bottom);
        m[10] = 1.0 / (far - near);
        m[12] = -(right + left) / (right - left);
        m[13] = -(top + bottom) / (top - bottom);
        m[14] = -near / (far - near);
        m[15] = 1.0;
        Self(m)
    }

    /// Orthographic projection for a camera that looks down -Z
    /// (right-handed, depth 0..1 as WebGPU wants): `left`/`right`/
    /// `top`/`bottom` are the view-space box edges, so a point at
    /// view z = -near maps to NDC z = 0 and z = -far to NDC z = 1.
    /// Unlike [`Mat4::orthographic`] (screen-space UI, +Z toward
    /// the viewer), this one is for view-space cameras — the
    /// shadow-map light camera uses it.
    pub fn orthographic_camera(
        left: f32,
        right: f32,
        top: f32,
        bottom: f32,
        near: f32,
        far: f32,
    ) -> Self {
        let mut m = [0.0; 16];
        m[0] = 2.0 / (right - left);
        m[5] = 2.0 / (top - bottom);
        m[10] = -1.0 / (far - near);
        m[12] = -(right + left) / (right - left);
        m[13] = -(top + bottom) / (top - bottom);
        m[14] = -near / (far - near);
        m[15] = 1.0;
        Self(m)
    }
    pub fn perspective(fov_y_rad: f32, aspect: f32, near: f32, far: f32) -> Self {
        let f = 1.0 / (fov_y_rad * 0.5).tan();
        let mut m = [0.0; 16];
        m[0] = f / aspect;
        m[5] = f;
        m[10] = far / (near - far);
        m[11] = -1.0;
        m[14] = (near * far) / (near - far);
        Self(m)
    }

    /// Look-at view matrix (right-handed, camera looks down -Z in view space).
    pub fn look_at(eye: [f32; 3], target: [f32; 3], up: [f32; 3]) -> Self {
        let fwd = normalize(sub(target, eye));
        let right = normalize(cross(fwd, up));
        let up2 = cross(right, fwd);
        // Rows: right, up2, -fwd; translation = -dot(axis, eye).
        let mut m = [0.0; 16];
        m[0] = right[0];
        m[1] = up2[0];
        m[2] = -fwd[0];
        m[4] = right[1];
        m[5] = up2[1];
        m[6] = -fwd[1];
        m[8] = right[2];
        m[9] = up2[2];
        m[10] = -fwd[2];
        m[12] = -dot(right, eye);
        m[13] = -dot(up2, eye);
        m[14] = dot(fwd, eye);
        m[15] = 1.0;
        Self(m)
    }
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn dot_f64(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn cross_f64(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn normalize(v: [f32; 3]) -> [f32; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-8);
    [v[0] / len, v[1] / len, v[2] / len]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_times_translation_is_translation() {
        let t = Mat4::translation(1.0, 2.0, 3.0);
        let m = Mat4::identity().mul(&t);
        assert_eq!(m, t);
    }

    #[test]
    fn orthographic_maps_screen_corners_to_ndc() {
        // 200x100 screen, y-down: top-left (0,0) -> (-1,+1),
        // bottom-right (200,100) -> (+1,-1), centre -> (0,0).
        let o = Mat4::orthographic(0.0, 200.0, 0.0, 100.0, -1.0, 1.0);
        let tl = apply3(&o, [0.0, 0.0, 0.0]);
        let br = apply3(&o, [200.0, 100.0, 0.0]);
        let c = apply3(&o, [100.0, 50.0, 0.0]);
        assert!((tl[0] + 1.0).abs() < 1e-5 && (tl[1] - 1.0).abs() < 1e-5);
        assert!((br[0] - 1.0).abs() < 1e-5 && (br[1] + 1.0).abs() < 1e-5);
        assert!((c[0]).abs() < 1e-5 && (c[1]).abs() < 1e-5);
    }

    #[test]
    fn orthographic_camera_maps_near_and_far_planes() {
        // Camera looking down -Z: a point at view z=-1 (near)
        // maps to NDC z = 0 and z=-10 (far) to NDC z = 1.
        let o = Mat4::orthographic_camera(-1.0, 1.0, 1.0, -1.0, 1.0, 10.0);
        let near = apply(&o, [0.0, 0.0, -1.0]);
        let far = apply(&o, [0.0, 0.0, -10.0]);
        assert!((near - 0.0).abs() < 1e-5, "near NDC z = {near}");
        assert!((far - 1.0).abs() < 1e-5, "far NDC z = {far}");
        let mid = apply(&o, [0.0, 0.0, -5.5]);
        assert!((mid - 0.5).abs() < 1e-5, "mid NDC z = {mid}");
    }

    #[test]
    fn perspective_maps_near_and_far_planes() {
        // With fov 90, aspect 1, near 1, far 10: a point at z=-1 (near)
        // should map to NDC z = 0 and z=-10 (far) to NDC z = 1.
        let p = Mat4::perspective(std::f32::consts::FRAC_PI_2, 1.0, 1.0, 10.0);
        let near = apply(&p, [0.0, 0.0, -1.0]);
        let far = apply(&p, [0.0, 0.0, -10.0]);
        assert!((near - 0.0).abs() < 1e-5, "near NDC z = {near}");
        assert!((far - 1.0).abs() < 1e-5, "far NDC z = {far}");
    }

    #[test]
    fn look_at_puts_target_at_origin_in_view_space() {
        let v = Mat4::look_at([0.0, 0.0, 5.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0]);
        let p = apply3(&v, [0.0, 0.0, 0.0]);
        assert!((p[0]).abs() < 1e-5 && (p[1]).abs() < 1e-5 && (p[2] + 5.0).abs() < 1e-5);
    }

    #[test]
    fn non_uniform_scale_normal_matrix_keeps_normals_perpendicular_to_surfaces() {
        let model = Mat4::trs(0.0, 0.0, 0.0, 0.31, -0.47, 0.82, 2.0, 0.5, 3.0);
        let normal = [1.0, 1.0, 0.0];
        let tangent = [1.0, -1.0, 0.0];
        let normal_matrix = model.normal_matrix();
        let world_normal = [
            normal_matrix[0][0] * normal[0]
                + normal_matrix[1][0] * normal[1]
                + normal_matrix[2][0] * normal[2],
            normal_matrix[0][1] * normal[0]
                + normal_matrix[1][1] * normal[1]
                + normal_matrix[2][1] * normal[2],
            normal_matrix[0][2] * normal[0]
                + normal_matrix[1][2] * normal[1]
                + normal_matrix[2][2] * normal[2],
        ];
        let world_tangent = model.rotate_vector(tangent);
        assert!(dot(world_normal, world_tangent).abs() < 1e-5);
    }

    #[test]
    fn normal_matrix_handles_small_but_invertible_uniform_scale() {
        let scale = 1e-5;
        let normal_matrix = Mat4::scale(scale, scale, scale).normal_matrix();

        // Uniform scale leaves the transform invertible at every nonzero
        // magnitude, and its inverse-transpose is reciprocal scale.
        for column in 0..3 {
            for row in 0..3 {
                let expected = if column == row { 1.0 / scale } else { 0.0 };
                assert!(
                    (normal_matrix[column][row] - expected).abs() < 1.0,
                    "normal matrix [{column}][{row}] = {}, expected {expected}",
                    normal_matrix[column][row]
                );
            }
        }
    }

    #[test]
    fn normal_matrix_handles_large_but_invertible_uniform_scale() {
        let scale = 1e20;
        let normal_matrix = Mat4::scale(scale, scale, scale).normal_matrix();
        for column in 0..3 {
            for row in 0..3 {
                let value = normal_matrix[column][row];
                if column == row {
                    assert!(
                        (value - 1e-20).abs() < 1e-25,
                        "normal matrix [{column}][{row}] = {value}, expected 1e-20"
                    );
                } else {
                    assert_eq!(value, 0.0);
                }
            }
        }
    }

    fn apply(m: &Mat4, p: [f32; 3]) -> f32 {
        let z = m.0[2] * p[0] + m.0[6] * p[1] + m.0[10] * p[2] + m.0[14];
        let w = m.0[3] * p[0] + m.0[7] * p[1] + m.0[11] * p[2] + m.0[15];
        z / w
    }

    fn apply3(m: &Mat4, p: [f32; 3]) -> [f32; 3] {
        let x = m.0[0] * p[0] + m.0[4] * p[1] + m.0[8] * p[2] + m.0[12];
        let y = m.0[1] * p[0] + m.0[5] * p[1] + m.0[9] * p[2] + m.0[13];
        let z = m.0[2] * p[0] + m.0[6] * p[1] + m.0[10] * p[2] + m.0[14];
        [x, y, z]
    }
}
