//! STANBEYOND Spark — renderer v0.1 (wgpu).
//!
//! Headless wgpu renderer: initialises an adapter/device with no
//! window and renders an [`engine_core::Scene`] to an offscreen
//! texture, returned as raw RGBA8 pixels via
//! [`Renderer::render_to_image`].
//!
//! Surface presentation ([`Presenter`]): the same frame can also be
//! rendered straight into a native window's swapchain and presented
//! with [`Renderer::render_presented`]. The surface is created from
//! raw window/display handles
//! ([`Renderer::create_presenter`]) — on Android that is the
//! `ANativeWindow` behind `android-activity`'s `NativeWindow`, so
//! the app needs no desktop window dependency; the API is
//! platform-generic and desktop can reuse it later. The headless and
//! surface paths share one scene encoder. The explicit
//! [`Renderer::render_to_image_with_camera`] method can select a custom view;
//! standard image and surface methods resolve `Scene.active_camera_id`,
//! falling back to the legacy default view when none is selected.
//! With the same view, the paths differ only in colour-target format (a surface
//! whose format is not `Rgba8UnormSrgb` gets its own pipeline set, built lazily
//! in `create_presenter`).
//!
//! Native video frames can be drawn fullscreen over a scene with
//! [`Renderer::render_presented_with_video`] or inspected headlessly with
//! [`Renderer::render_to_image_with_video`]. The caller owns decoding,
//! timing, and audio; Android/Web decoder and editor-session wiring remain
//! separate work.
//!
//! Drawing model:
//! * `Sprite2d` objects are drawn as textured quads in the XY
//!   plane at their position/rotation/scale. When the sprite's
//!   `asset` path is a readable PNG it is decoded
//!   ([`decode_png_rgba8`]) and uploaded as a GPU texture, and the
//!   quad samples it (instance colour is the material base colour
//!   only, so the texture pixels show through; PNG alpha blends
//!   through the quad pipeline). When the asset is missing, not a
//!   PNG, or undecodable, the sprite falls back to the
//!   deterministic hash colour of the object name (see
//!   `object_colour`), so a broken asset never fails the frame.
//!   `Text` objects are drawn as near-white quads (no texture).
//!   Sprite textures are cached per asset path + content hash
//!   (see [`Renderer::sprite_texture_stats`]).
//! * `Model3d` objects load supported imported triangle geometry from
//!   their asset path, preserve source normals when available (generating
//!   them otherwise), and cache GPU buffers; absent assets fall back to
//!   the coloured cube. `Box3d` objects remain cubes.
//!   glTF node transforms are baked into imported positions. Assigned glTF
//!   PBR factors, base-colour, metallic-roughness and tangent-space normal
//!   maps, and OPAQUE/MASK/BLEND alpha modes are applied per primitive;
//!   occlusion/emissive maps, skinning and animation are not.
//! * `Light` objects are drawn as small emissive gizmo cubes at
//!   their position (see [`lighting::light_gizmos`]); `Camera`
//!   objects are not drawn (they are not visible geometry).
//!   Standard rendering resolves the selected scene camera, or
//!   keeps the legacy default view if no camera is selected;
//!   `render_to_image_with_camera` accepts an explicit view override.
//!
//! Automatic lighting (see [`lighting`]): every visible `Light`
//! object in the scene is uploaded to the shader (up to 8) and
//! evaluated per fragment against each object's material via the
//! (light type × material kind) dispatch registry. Falloff,
//! spot cones and Cook-Torrance PBR response are real. Lighting
//! is tiered (see [`lighting::effective_tier`]): tier 1 is raster
//! PBR with real directional + point/spot (cube) shadow maps,
//! the directional frustum fitted to the scene bounds; tiers 2–4
//! (ray tracing) are scaffolded — the adapter reports no ray
//! tracing on this VM, so they fall back to tier 1 (see
//! `lighting` docs + README). Light objects are drawn as small
//! emissive gizmo cubes so they are visible in the viewport.
//!
//! Frame generation (see [`frame_gen`]): vendor + capability
//! detection from the adapter info, resolved via
//! `engine_core::frame_gen_for_mode`. FSR 3: all 37 vendored
//! passes load on a Vulkan device that grants the required
//! features (patched SPIR-V + passthrough), proven by the
//! construction-time probe ([`Renderer::fsr_support`]) — but
//! the `FsrPipeline` module that dispatches the chain and
//! generates frames is not built yet, so selecting FSR resolves
//! in the dropdown without generating frames (see
//! [`frame_gen::FSR3_MISSING_INPUTS`]). DLSS is selectable
//! wherever the capability says so and activates through NGX
//! (see [`dlss`]); the dropdown options the renderer reports
//! ([`Renderer::frame_gen_options`]) label each mode honestly
//! and carry the real DLSS probe status
//! ([`Renderer::dlss_status`]). A separate, clearly-labelled generic frame
//! interpolation pass (blend-based, NOT FSR) exists on the CPU
//! ([`frame_gen::interpolate_frames_cpu`]) and as a wgpu
//! compute pass ([`Renderer::interpolate_frames_gpu`]) — see
//! `frame_gen` docs + README for the honest status and the
//! licences.
//!
//! Backend preference — Vulkan first (Stanley's binding choice,
//! 2026-11-27): `Renderer::new` tries adapters in the order
//! returned by [`preferred_backend_order`]: Vulkan (then Vulkan
//! fallback), then DirectX 12 (then DX12 fallback), then any
//! backend with a fallback adapter, then GLES. Vulkan is preferred
//! wherever it is available — including on Windows — and DirectX 12
//! is only a fallback; hardware with neither falls back gracefully
//! to GLES. On this VM `mesa-vulkan-drivers` (lavapipe) is installed,
//! so the Vulkan path wins: the adapter reports as
//! `llvmpipe (LLVM 20.1.2, 256 bits) (Vulkan, Cpu)`.

pub mod dlss;
pub mod dlss_download;
pub mod frame_gen;
pub mod lighting;
mod math;
pub mod stereo;
pub mod vector_path;

/// Re-exported so crates without a `wgpu` dependency (notably the
/// editor, which installs the VR stereo submitter) can name the
/// swapchain colour format [`Renderer::stereo_submitter`] takes.
/// `wgpu` is a direct, non-optional dependency of this crate.
pub use wgpu::TextureFormat;

use anyhow::{bail, Context, Result};
use bytemuck::{Pod, Zeroable};
use engine_core::{
    CameraProjection, FrameGenCapability, FrameGenMode, GameObject, LightingTier, ObjectKind,
    Scene,
};
use dlss::{probe_dlss, DlssError, DlssFrameInputs, DlssStatus};
#[cfg(not(target_family = "wasm"))]
use dlss::{ngx_data_path, DlssHost, DlssSession};
use frame_gen::{
    apply_jitter_to_view_proj, detect_capabilities, frame_gen_options, halton_jitter,
    probe_fsr_support, FrameGenInputs, FrameGenOption, FrameGenState, FrameGenUniforms,
    FsrSupport, DEPTH_EXTRACT_SHADER, DEPTH_FORMAT, VELOCITY_FORMAT,
};
use importers::{
    ImportedAlphaMode, ImportedFilterMode, ImportedModel, ImportedPbrFactors, ImportedSampler,
    ImportedWrapMode,
};
use lighting::{
    collect_lights, effective_tier, light_gizmos, light_space_matrix_for_bounds, material_code,
    omni_face_view_proj, omni_shadow_caster, quality_options, scene_bounds,
    scene_bounds_with_model_bounds, shadow_caster, LightingUniforms, QualityOption, SceneBounds,
    ShadowUniforms, LIGHT_GIZMO_SIZE, OMNI_SHADOW_MAP_SIZE, SHADOW_MAP_SIZE,
};
use math::Mat4;
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use softbody::DeformedSurfaceMesh;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::time::Instant;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use vector_path::{
    tessellate as tessellate_ui_path, tessellate_stroke as tessellate_ui_stroke, UiPath,
    UiStrokePath, MAX_UI_PATHS_PER_FRAME, MAX_UI_PATH_INDICES_PER_FRAME,
    MAX_UI_PATH_VERTICES_PER_FRAME,
};
use video::VideoFrame;
use wgpu::util::DeviceExt;

/// Resolve the scene's explicitly selected perspective camera.
///
/// Camera transforms use position in world space and Euler radians in the
/// renderer's `Rz * Ry * Rx` order. The camera looks along local -Z with local
/// +Y as up; scale is ignored. A camera with no projection component uses
/// `CameraSettings::default`. A scene with no active camera returns `None` so
/// callers can preserve their established default view. A stale, ambiguous,
/// or non-camera reference is an error rather than an implicit object-order
/// fallback. Orthographic scene cameras are supported by the standard scene
/// render paths; this compatibility helper returns an error for those cameras
/// because [`RenderCamera`] represents perspective views only.
pub fn render_camera_for_scene(scene: &Scene) -> Result<Option<RenderCamera>> {
    resolved_scene_camera(scene)?
        .map(|camera| camera.to_perspective())
        .transpose()
}

fn resolved_scene_camera(scene: &Scene) -> Result<Option<SceneRenderCamera>> {
    let Some(active_id) = scene.active_camera_id.as_deref() else {
        return Ok(None);
    };
    let mut matches = scene.objects.iter().filter(|object| object.id == active_id);
    let Some(object) = matches.next() else {
        bail!("active camera id '{active_id}' does not match a scene object");
    };
    if matches.next().is_some() {
        bail!("active camera id '{active_id}' matches multiple scene objects");
    }
    if object.kind != ObjectKind::Camera {
        bail!("active camera id '{active_id}' refers to a non-camera object");
    }

    let rotation = Mat4::rotation_euler(object.rotation.x, object.rotation.y, object.rotation.z);
    let transform_direction = |vector: [f32; 3]| {
        [
            rotation.0[0] * vector[0] + rotation.0[4] * vector[1] + rotation.0[8] * vector[2],
            rotation.0[1] * vector[0] + rotation.0[5] * vector[1] + rotation.0[9] * vector[2],
            rotation.0[2] * vector[0] + rotation.0[6] * vector[1] + rotation.0[10] * vector[2],
        ]
    };
    let position = [object.position.x, object.position.y, object.position.z];
    let forward = transform_direction([0.0, 0.0, -1.0]);
    let up = transform_direction([0.0, 1.0, 0.0]);
    let settings = object.camera_settings.unwrap_or_default();
    let projection = match settings.projection {
        CameraProjection::Perspective => SceneProjection::Perspective {
            vertical_fov_degrees: settings.vertical_fov_degrees,
        },
        CameraProjection::Orthographic => SceneProjection::Orthographic {
            vertical_height: settings.orthographic_height,
        },
    };
    let camera = SceneRenderCamera {
        position,
        target: [
            position[0] + forward[0],
            position[1] + forward[1],
            position[2] + forward[2],
        ],
        up,
        projection,
        near_plane: settings.near_plane,
        far_plane: settings.far_plane,
    };
    camera.view_projection(1.0)?;
    Ok(Some(camera))
}

fn scene_camera_or_default(scene: &Scene) -> Result<SceneRenderCamera> {
    Ok(resolved_scene_camera(scene)?.unwrap_or_else(|| RenderCamera::default().into()))
}

fn validate_surface_size(width: u32, height: u32, max_dimension: u32) -> Result<()> {
    if width == 0 || height == 0 {
        bail!("width and height must be > 0");
    }
    if width > max_dimension || height > max_dimension {
        bail!("surface dimensions must not exceed device limit {max_dimension}");
    }
    Ok(())
}

/// One vertex: position + normal + a face-shading factor (1.0 = full bright).
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct Vertex {
    position: [f32; 3],
    normal: [f32; 3],
    shade: f32,
    material_tex_coords: [f32; 4],
    normal_tex_coords: [f32; 2],
    tangent: [f32; 4],
}

impl Vertex {
    const fn new(x: f32, y: f32, z: f32, nx: f32, ny: f32, nz: f32, shade: f32) -> Self {
        Self {
            position: [x, y, z],
            normal: [nx, ny, nz],
            shade,
            material_tex_coords: [0.0, 0.0, 0.0, 0.0],
            normal_tex_coords: [0.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        }
    }

    /// Quad vertex with texture coordinates: `u` runs left→right,
    /// `v` runs top→bottom of the image (PNG row 0 is the top, and
    /// the vertex at y = -0.5 is the bottom of the quad, so it
    /// samples v = 1). The same UV is written to the base-colour,
    /// metallic-roughness and normal-map coordinate slots.
    const fn textured(
        x: f32,
        y: f32,
        z: f32,
        nx: f32,
        ny: f32,
        nz: f32,
        shade: f32,
        u: f32,
        v: f32,
    ) -> Self {
        Self {
            position: [x, y, z],
            normal: [nx, ny, nz],
            shade,
            material_tex_coords: [u, v, u, v],
            normal_tex_coords: [u, v],
            tangent: [1.0, 0.0, 0.0, 1.0],
        }
    }
}

/// Decode a PNG file's bytes to RGBA8 pixels (row 0 = image top).
/// Palette, grayscale, RGB, RGBA, 8- and 16-bit sources are all
/// normalized to 8-bit RGBA via `png::Transformations::normalize_to_color8`.
/// Returns `(width, height, rgba8_bytes)`. APNG frames beyond the
/// first are ignored (the first frame is the sprite).
pub fn decode_png_rgba8(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder
        .read_info()
        .context("PNG header is invalid or unsupported")?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut buf)
        .context("PNG pixel data could not be decoded")?;
    let width = info.width;
    let height = info.height;
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .context("PNG dimensions overflow addressable memory")?;
    if buf.len() != expected {
        bail!(
            "decoded PNG is {} bytes, expected {expected} for {width}x{height} RGBA8",
            buf.len()
        );
    }
    Ok((width, height, buf))
}

/// Compute the axis-aligned bounds of imported geometry in model-local space.
/// Importers bake node transforms into positions, so these bounds match the
/// coordinates consumed by the renderer's object transform.
fn imported_model_local_bounds(model: &ImportedModel) -> Option<SceneBounds> {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for primitive in model
        .primitives
        .iter()
        .filter(|primitive| !primitive.indices.is_empty())
    {
        for position in &primitive.positions {
            if position.iter().any(|component| !component.is_finite()) {
                return None;
            }
            for axis in 0..3 {
                min[axis] = min[axis].min(position[axis]);
                max[axis] = max[axis].max(position[axis]);
            }
        }
    }
    min[0].is_finite().then_some(SceneBounds { min, max })
}

/// Build renderer vertices from imported triangle-list geometry. Source normals
/// are preferred; formats without normals use area-weighted generated normals.
/// Tangents are reconstructed from the normal-map UV set when present.
fn imported_vertices(
    positions: &[[f32; 3]],
    indices: &[u32],
    source_normals: &[[f32; 3]],
    tex_coords: &[[f32; 2]],
    metallic_roughness_tex_coords: &[[f32; 2]],
    normal_tex_coords: &[[f32; 2]],
) -> Result<Vec<Vertex>> {
    if positions.len() > u32::MAX as usize {
        bail!("imported mesh has more than u32::MAX vertices");
    }
    if indices.len() > u32::MAX as usize {
        bail!("imported mesh has more than u32::MAX indices");
    }
    if !indices.len().is_multiple_of(3) {
        bail!("imported mesh index count is not a triangle list");
    }
    if !source_normals.is_empty() && source_normals.len() != positions.len() {
        bail!("imported mesh normal count does not match its positions");
    }
    if !tex_coords.is_empty() && tex_coords.len() != positions.len() {
        bail!("imported mesh texture-coordinate count does not match its positions");
    }
    if !metallic_roughness_tex_coords.is_empty()
        && metallic_roughness_tex_coords.len() != positions.len()
    {
        bail!(
            "imported mesh metallic-roughness texture-coordinate count does not match its positions"
        );
    }
    if !normal_tex_coords.is_empty() && normal_tex_coords.len() != positions.len() {
        bail!("imported mesh normal-map texture-coordinate count does not match its positions");
    }
    if source_normals
        .iter()
        .flat_map(|normal| normal.iter())
        .any(|component| !component.is_finite())
    {
        bail!("imported mesh contains a non-finite normal");
    }
    if tex_coords
        .iter()
        .flat_map(|coords| coords.iter())
        .any(|component| !component.is_finite())
        || metallic_roughness_tex_coords
            .iter()
            .flat_map(|coords| coords.iter())
            .any(|component| !component.is_finite())
        || normal_tex_coords
            .iter()
            .flat_map(|coords| coords.iter())
            .any(|component| !component.is_finite())
    {
        bail!("imported mesh contains a non-finite texture coordinate");
    }
    if positions
        .iter()
        .flat_map(|position| position.iter())
        .any(|component| !component.is_finite())
    {
        bail!("imported mesh contains a non-finite position");
    }

    let mut generated_normals = vec![[0.0f32; 3]; positions.len()];
    for triangle in indices.chunks_exact(3) {
        let [a, b, c] = [
            triangle[0] as usize,
            triangle[1] as usize,
            triangle[2] as usize,
        ];
        if a >= positions.len() || b >= positions.len() || c >= positions.len() {
            bail!("imported mesh index is out of bounds");
        }
        let p0 = positions[a];
        let p1 = positions[b];
        let p2 = positions[c];
        let ab = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
        let ac = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
        let face = [
            ab[1] * ac[2] - ab[2] * ac[1],
            ab[2] * ac[0] - ab[0] * ac[2],
            ab[0] * ac[1] - ab[1] * ac[0],
        ];
        if face.iter().all(|component| component.is_finite()) {
            for vertex in [a, b, c] {
                for (axis, component) in face.iter().enumerate() {
                    generated_normals[vertex][axis] += component;
                }
            }
        }
    }

    let mut tangent_sums = vec![[0.0f32; 3]; positions.len()];
    let mut bitangent_sums = vec![[0.0f32; 3]; positions.len()];
    if !normal_tex_coords.is_empty() {
        for triangle in indices.chunks_exact(3) {
            let [a, b, c] = [
                triangle[0] as usize,
                triangle[1] as usize,
                triangle[2] as usize,
            ];
            let p0 = positions[a];
            let p1 = positions[b];
            let p2 = positions[c];
            let uv0 = normal_tex_coords[a];
            let uv1 = normal_tex_coords[b];
            let uv2 = normal_tex_coords[c];
            let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
            let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
            let du1 = [uv1[0] - uv0[0], uv1[1] - uv0[1]];
            let du2 = [uv2[0] - uv0[0], uv2[1] - uv0[1]];
            let determinant = du1[0] * du2[1] - du1[1] * du2[0];
            if !determinant.is_finite() || determinant.abs() <= 1.0e-10 {
                continue;
            }
            let inverse = determinant.recip();
            let tangent = [
                (e1[0] * du2[1] - e2[0] * du1[1]) * inverse,
                (e1[1] * du2[1] - e2[1] * du1[1]) * inverse,
                (e1[2] * du2[1] - e2[2] * du1[1]) * inverse,
            ];
            let bitangent = [
                (e2[0] * du1[0] - e1[0] * du2[0]) * inverse,
                (e2[1] * du1[0] - e1[1] * du2[0]) * inverse,
                (e2[2] * du1[0] - e1[2] * du2[0]) * inverse,
            ];
            if tangent
                .iter()
                .chain(bitangent.iter())
                .all(|component| component.is_finite())
            {
                for vertex in [a, b, c] {
                    for axis in 0..3 {
                        tangent_sums[vertex][axis] += tangent[axis];
                        bitangent_sums[vertex][axis] += bitangent[axis];
                    }
                }
            }
        }
    }

    let normalize = |vector: [f32; 3]| {
        let length = (vector[0] * vector[0] + vector[1] * vector[1] + vector[2] * vector[2]).sqrt();
        if length.is_finite() && length > 1.0e-10 {
            Some([vector[0] / length, vector[1] / length, vector[2] / length])
        } else {
            None
        }
    };
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let cross = |a: [f32; 3], b: [f32; 3]| {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    Ok(positions
        .iter()
        .enumerate()
        .map(|(index, position)| {
            let normal = source_normals
                .get(index)
                .copied()
                .and_then(normalize)
                .or_else(|| normalize(generated_normals[index]))
                .unwrap_or([0.0, 1.0, 0.0]);
            let tangent_candidate = tangent_sums[index];
            let orthogonal_tangent = [
                tangent_candidate[0] - normal[0] * dot(normal, tangent_candidate),
                tangent_candidate[1] - normal[1] * dot(normal, tangent_candidate),
                tangent_candidate[2] - normal[2] * dot(normal, tangent_candidate),
            ];
            let fallback_axis = if normal[2].abs() < 0.9 {
                [0.0, 0.0, 1.0]
            } else {
                [0.0, 1.0, 0.0]
            };
            let tangent = normalize(orthogonal_tangent)
                .or_else(|| normalize(cross(fallback_axis, normal)))
                .unwrap_or([1.0, 0.0, 0.0]);
            let handedness = if dot(cross(normal, tangent), bitangent_sums[index]) < 0.0 {
                -1.0
            } else {
                1.0
            };
            let mut vertex = Vertex::new(
                position[0],
                position[1],
                position[2],
                normal[0],
                normal[1],
                normal[2],
                1.0,
            );
            if let Some(coords) = tex_coords.get(index) {
                vertex.material_tex_coords[0..2].copy_from_slice(coords);
            }
            if let Some(coords) = metallic_roughness_tex_coords.get(index) {
                vertex.material_tex_coords[2..4].copy_from_slice(coords);
            }
            if let Some(coords) = normal_tex_coords.get(index) {
                vertex.normal_tex_coords = *coords;
            }
            vertex.tangent = [tangent[0], tangent[1], tangent[2], handedness];
            vertex
        })
        .collect())
}

/// Unit quad in the XY plane, centred on the origin, 1x1 units.
/// Two triangles, counter-clockwise when viewed from +Z. Normal +Z.
/// Texture coordinates cover the full image: the bottom-left
/// vertex samples the bottom-left texel (v = 1, PNG row order).
const QUAD_VERTICES: &[Vertex] = &[
    Vertex::textured(-0.5, -0.5, 0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 1.0),
    Vertex::textured(0.5, -0.5, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0),
    Vertex::textured(0.5, 0.5, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 0.0),
    Vertex::textured(-0.5, -0.5, 0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 1.0),
    Vertex::textured(0.5, 0.5, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 0.0),
    Vertex::textured(-0.5, 0.5, 0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0),
];

/// Unit cube centred on the origin, 1x1x1 units. 12 triangles with
/// per-face shading and outward normals.
const CUBE_VERTICES: &[Vertex] = &[
    // +Z front (bright)
    Vertex::new(-0.5, -0.5, 0.5, 0.0, 0.0, 1.0, 1.0),
    Vertex::new(0.5, -0.5, 0.5, 0.0, 0.0, 1.0, 1.0),
    Vertex::new(0.5, 0.5, 0.5, 0.0, 0.0, 1.0, 1.0),
    Vertex::new(-0.5, -0.5, 0.5, 0.0, 0.0, 1.0, 1.0),
    Vertex::new(0.5, 0.5, 0.5, 0.0, 0.0, 1.0, 1.0),
    Vertex::new(-0.5, 0.5, 0.5, 0.0, 0.0, 1.0, 1.0),
    // -Z back (dark)
    Vertex::new(0.5, -0.5, -0.5, 0.0, 0.0, -1.0, 0.45),
    Vertex::new(-0.5, -0.5, -0.5, 0.0, 0.0, -1.0, 0.45),
    Vertex::new(-0.5, 0.5, -0.5, 0.0, 0.0, -1.0, 0.45),
    Vertex::new(0.5, -0.5, -0.5, 0.0, 0.0, -1.0, 0.45),
    Vertex::new(-0.5, 0.5, -0.5, 0.0, 0.0, -1.0, 0.45),
    Vertex::new(0.5, 0.5, -0.5, 0.0, 0.0, -1.0, 0.45),
    // +X right
    Vertex::new(0.5, -0.5, 0.5, 1.0, 0.0, 0.0, 0.8),
    Vertex::new(0.5, -0.5, -0.5, 1.0, 0.0, 0.0, 0.8),
    Vertex::new(0.5, 0.5, -0.5, 1.0, 0.0, 0.0, 0.8),
    Vertex::new(0.5, -0.5, 0.5, 1.0, 0.0, 0.0, 0.8),
    Vertex::new(0.5, 0.5, -0.5, 1.0, 0.0, 0.0, 0.8),
    Vertex::new(0.5, 0.5, 0.5, 1.0, 0.0, 0.0, 0.8),
    // -X left
    Vertex::new(-0.5, -0.5, -0.5, -1.0, 0.0, 0.0, 0.8),
    Vertex::new(-0.5, -0.5, 0.5, -1.0, 0.0, 0.0, 0.8),
    Vertex::new(-0.5, 0.5, 0.5, -1.0, 0.0, 0.0, 0.8),
    Vertex::new(-0.5, -0.5, -0.5, -1.0, 0.0, 0.0, 0.8),
    Vertex::new(-0.5, 0.5, 0.5, -1.0, 0.0, 0.0, 0.8),
    Vertex::new(-0.5, 0.5, -0.5, -1.0, 0.0, 0.0, 0.8),
    // +Y top (brightest)
    Vertex::new(-0.5, 0.5, 0.5, 0.0, 1.0, 0.0, 1.0),
    Vertex::new(0.5, 0.5, 0.5, 0.0, 1.0, 0.0, 1.0),
    Vertex::new(0.5, 0.5, -0.5, 0.0, 1.0, 0.0, 1.0),
    Vertex::new(-0.5, 0.5, 0.5, 0.0, 1.0, 0.0, 1.0),
    Vertex::new(0.5, 0.5, -0.5, 0.0, 1.0, 0.0, 1.0),
    Vertex::new(-0.5, 0.5, -0.5, 0.0, 1.0, 0.0, 1.0),
    // -Y bottom (darkest)
    Vertex::new(-0.5, -0.5, -0.5, 0.0, -1.0, 0.0, 0.35),
    Vertex::new(0.5, -0.5, -0.5, 0.0, -1.0, 0.0, 0.35),
    Vertex::new(0.5, -0.5, 0.5, 0.0, -1.0, 0.0, 0.35),
    Vertex::new(-0.5, -0.5, -0.5, 0.0, -1.0, 0.0, 0.35),
    Vertex::new(0.5, -0.5, 0.5, 0.0, -1.0, 0.0, 0.35),
    Vertex::new(-0.5, -0.5, 0.5, 0.0, -1.0, 0.0, 0.35),
];

/// Per-instance data: model + inverse-transpose normal matrices,
/// albedo colour, and material params (metallic, roughness, emissive
/// strength, material-kind code), plus the previous frame's model
/// matrix for the velocity output (see `shader.wgsl`:
/// `vs_velocity` reprojects each vertex with it). 224 bytes.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct Instance {
    model: [f32; 16],
    normal: [[f32; 4]; 3],
    colour: [f32; 4],
    material: [f32; 4],
    // x = alpha mode, y = alpha cutoff, z = normal scale, w = use normal map.
    render_params: [f32; 4],
    /// Previous frame's model matrix. First frame / new object:
    /// identical to `model`, so the velocity is exactly zero.
    prev_model: [f32; 16],
}

fn apply_imported_pbr_factors(
    instance: &mut Instance,
    fallback_colour: [f32; 4],
    pbr_factors: Option<ImportedPbrFactors>,
    alpha_mode: ImportedAlphaMode,
    alpha_cutoff: f32,
    normal_scale: f32,
    use_normal_map: bool,
) {
    instance.render_params = [
        match alpha_mode {
            ImportedAlphaMode::Opaque => 0.0,
            ImportedAlphaMode::Mask => 1.0,
            ImportedAlphaMode::Blend => 2.0,
        },
        alpha_cutoff,
        normal_scale,
        if use_normal_map { 1.0 } else { 0.0 },
    ];
    if let Some(factors) = pbr_factors {
        for channel in 0..4 {
            instance.colour[channel] *= factors.base_color_factor[channel];
        }
        instance.material[0] *= factors.metallic_factor;
        instance.material[1] *= factors.roughness_factor;
    } else {
        for channel in 0..4 {
            instance.colour[channel] *= fallback_colour[channel];
        }
    }
}

struct GpuMeshPrimitive {
    vertex_buffer: wgpu::Buffer,
    index_buffer: wgpu::Buffer,
    index_count: u32,
    pbr_factors: Option<ImportedPbrFactors>,
    texture_bind_group: wgpu::BindGroup,
    alpha_mode: ImportedAlphaMode,
    alpha_cutoff: f32,
    normal_scale: f32,
    use_normal_map: bool,
}

struct GpuDeformedSurface {
    vertex_buffer: wgpu::Buffer,
    index_buffer: wgpu::Buffer,
    index_count: u32,
}

#[derive(Clone)]
struct GpuTexture {
    _texture: wgpu::Texture,
    srgb_view: wgpu::TextureView,
    linear_view: wgpu::TextureView,
    sampler: wgpu::Sampler,
    bind_group: wgpu::BindGroup,
    /// Pixel dimensions, for the grounded VRAM estimate.
    width: u32,
    height: u32,
    /// Uploaded bytes (width × height × 4, RGBA8, one mip level).
    byte_len: u64,
}

fn create_gpu_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    layout: &wgpu::BindGroupLayout,
    width: u32,
    height: u32,
    rgba8: &[u8],
    sampler_state: ImportedSampler,
) -> Result<GpuTexture> {
    let expected_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .context("texture dimensions overflow addressable memory")?;
    if width == 0 || height == 0 || rgba8.len() != expected_len {
        bail!("invalid imported RGBA8 texture dimensions or pixel data length");
    }
    if width > device.limits().max_texture_dimension_2d
        || height > device.limits().max_texture_dimension_2d
    {
        bail!("imported texture dimensions exceed the device limit");
    }
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("imported-base-color-texture-srgb"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[wgpu::TextureFormat::Rgba8Unorm],
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        rgba8,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width * 4),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    let srgb_view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let linear_view = texture.create_view(&wgpu::TextureViewDescriptor {
        format: Some(wgpu::TextureFormat::Rgba8Unorm),
        ..Default::default()
    });
    let address_mode = |mode| match mode {
        ImportedWrapMode::ClampToEdge => wgpu::AddressMode::ClampToEdge,
        ImportedWrapMode::MirroredRepeat => wgpu::AddressMode::MirrorRepeat,
        ImportedWrapMode::Repeat => wgpu::AddressMode::Repeat,
    };
    let filter = |mode| match mode {
        ImportedFilterMode::Nearest => wgpu::FilterMode::Nearest,
        ImportedFilterMode::Linear => wgpu::FilterMode::Linear,
    };
    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("imported-base-color-sampler"),
        address_mode_u: address_mode(sampler_state.wrap_s),
        address_mode_v: address_mode(sampler_state.wrap_t),
        address_mode_w: wgpu::AddressMode::ClampToEdge,
        mag_filter: filter(sampler_state.mag_filter),
        min_filter: filter(sampler_state.min_filter),
        mipmap_filter: wgpu::MipmapFilterMode::Nearest,
        lod_min_clamp: 0.0,
        lod_max_clamp: 0.0,
        ..Default::default()
    });
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("imported-material-texture-bind-group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&srgb_view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(&sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(&linear_view),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::Sampler(&sampler),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::TextureView(&linear_view),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: wgpu::BindingResource::Sampler(&sampler),
            },
        ],
    });
    Ok(GpuTexture {
        _texture: texture,
        srgb_view,
        linear_view,
        sampler,
        bind_group,
        width,
        height,
        byte_len: (width as u64) * (height as u64) * 4,
    })
}

fn create_material_texture_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    base_color: &GpuTexture,
    metallic_roughness: &GpuTexture,
    normal: &GpuTexture,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("imported-primitive-material-textures"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&base_color.srgb_view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(&base_color.sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(&metallic_roughness.linear_view),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::Sampler(&metallic_roughness.sampler),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::TextureView(&normal.linear_view),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: wgpu::BindingResource::Sampler(&normal.sampler),
            },
        ],
    })
}

struct GpuMesh {
    primitives: Vec<GpuMeshPrimitive>,
    _textures: Vec<GpuTexture>,
    /// Imported positions in model-local space, used to fit shadow maps.
    local_bounds: Option<SceneBounds>,
    /// Total uploaded vertices across primitives, for the
    /// grounded VRAM estimate.
    vertex_count: u64,
    /// Total uploaded indices across primitives.
    index_count: u64,
    /// Total uploaded texture bytes across the mesh's textures.
    texture_bytes: u64,
}

/// One cached sprite texture: the uploaded GPU texture plus the
/// content fingerprint that invalidates it when the file changes.
struct CachedSpriteTexture {
    fingerprint: AssetFingerprint,
    texture: Arc<GpuTexture>,
}

/// Grounded GPU memory figures for a scene, read from the
/// renderer's real caches — the input the profiler's grounded
/// VRAM estimate is computed from (see `profiler`). Every figure
/// here is measured from uploaded GPU resources, not assumed:
/// imported-mesh vertices/indices/textures come from the mesh
/// cache, sprite textures from the sprite cache, shadow maps
/// from the active casters. The result is still labelled a
/// *grounded estimate*, not a measured allocation, because wgpu
/// exposes no GPU-allocated-bytes counter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SceneGpuStats {
    /// Uploaded imported-mesh vertex bytes (vertices × 32) for
    /// the scene's cached model assets.
    pub mesh_vertex_bytes: u64,
    /// Uploaded imported-mesh index bytes (indices × 4).
    pub mesh_index_bytes: u64,
    /// Uploaded imported-mesh texture bytes.
    pub mesh_texture_bytes: u64,
    /// Uploaded sprite texture bytes (real PNG dimensions).
    pub sprite_texture_bytes: u64,
    /// Number of distinct sprite textures in the cache for this scene.
    pub sprite_texture_count: usize,
    /// Shadow-map bytes for the active casters this frame:
    /// 1024×1024×4 per directional map, 6 × 1024×1024×4 per
    /// omni (cube) map.
    pub shadow_map_bytes: u64,
    /// Model3d/Box3d objects whose asset was NOT in the mesh
    /// cache (fallback cubes) — the profiler must still assume
    /// geometry for these, and this count says how many.
    pub uncached_model_objects: usize,
    /// Sprite2d objects whose PNG was missing/undecodable and
    /// fell back to the hash colour (no texture uploaded).
    pub untextured_sprite_objects: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct AssetFingerprint {
    file_size: u64,
    modified: Option<SystemTime>,
    content_hash: u64,
}

impl AssetFingerprint {
    fn from_contents(
        contents: &[u8],
        modified: Option<SystemTime>,
        external_sidecars: &[Vec<u8>],
    ) -> Self {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        contents.hash(&mut hasher);
        for sidecar in external_sidecars {
            sidecar.hash(&mut hasher);
        }
        Self {
            file_size: contents.len() as u64,
            modified,
            content_hash: hasher.finish(),
        }
    }
}

struct CachedGpuMesh {
    fingerprint: AssetFingerprint,
    mesh: Arc<GpuMesh>,
}

struct MeshBatch {
    mesh: Arc<GpuMesh>,
    instances: Vec<Instance>,
    fallback_colours: Vec<[f32; 4]>,
    sort_depths: Vec<f32>,
}

struct PreparedMeshBatch {
    mesh: Arc<GpuMesh>,
    primitive_instance_buffers: Vec<wgpu::Buffer>,
    primitive_instance_buffer_indices: Vec<usize>,
    instance_count: u32,
    sort_depths: Vec<f32>,
}

#[derive(Clone, Copy)]
struct TransparentDraw {
    batch_index: usize,
    primitive_index: usize,
    instance_index: u32,
    depth: f32,
}

/// Deterministic fallback tint for objects without imported material colour;
/// sprite quads and missing-asset placeholders remain visibly distinct.
fn object_colour(name: &str, kind: ObjectKind) -> [f32; 4] {
    let mut h: u32 = 2166136261;
    for b in name.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(16777619);
    }
    // Golden-angle hue spread, fixed saturation/value.
    let hue = ((h % 360) as f32) / 360.0;
    let (r, g, b) = hsv_to_rgb(hue, 0.65, 0.95);
    match kind {
        ObjectKind::Text => [0.95, 0.95, 0.92, 1.0],
        _ => [r, g, b, 1.0],
    }
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (f32, f32, f32) {
    let c = v * s;
    let x = c * (1.0 - ((h * 6.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h * 6.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    (r + m, g + m, b + m)
}

fn camera_distance(x: f32, y: f32, z: f32, eye: [f32; 3]) -> f32 {
    ((x - eye[0]).powi(2) + (y - eye[1]).powi(2) + (z - eye[2]).powi(2)).sqrt()
}

/// A solid-colour rectangle in screen-pixel coordinates, drawn on
/// top of a rendered frame. Used by the Android wgpu UI for panel
/// backgrounds, tab bars and control swatches (see editor's
/// `android_ui` module). Colour is linear RGBA; the frame's sRGB
/// encoding applies on write.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UiRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub colour: [f32; 4],
}

impl UiRect {
    pub fn new(x: f32, y: f32, width: f32, height: f32, colour: [f32; 4]) -> Self {
        Self {
            x,
            y,
            width,
            height,
            colour,
        }
    }
}

/// Vertex attributes for the per-vertex buffer (position, normal,
/// face-shading factor, packed material UVs and tangent frame). `'static` so the layout can be rebuilt for
/// a new colour format long after `Renderer::new` returns.
const VERTEX_ATTRIBUTES: &[wgpu::VertexAttribute] = &[
    wgpu::VertexAttribute {
        offset: 0,
        shader_location: 0,
        format: wgpu::VertexFormat::Float32x3,
    },
    wgpu::VertexAttribute {
        offset: 12,
        shader_location: 1,
        format: wgpu::VertexFormat::Float32x3,
    },
    wgpu::VertexAttribute {
        offset: 24,
        shader_location: 2,
        format: wgpu::VertexFormat::Float32,
    },
    wgpu::VertexAttribute {
        offset: 28,
        shader_location: 3,
        format: wgpu::VertexFormat::Float32x4,
    },
    wgpu::VertexAttribute {
        offset: 44,
        shader_location: 4,
        format: wgpu::VertexFormat::Float32x2,
    },
    wgpu::VertexAttribute {
        offset: 52,
        shader_location: 5,
        format: wgpu::VertexFormat::Float32x4,
    },
];

/// Vertex attributes for the per-instance buffer (model matrix,
/// inverse-transpose normal matrix, albedo colour, material params).
const INSTANCE_ATTRIBUTES: &[wgpu::VertexAttribute] = &[
    wgpu::VertexAttribute {
        offset: 0,
        shader_location: 6,
        format: wgpu::VertexFormat::Float32x4,
    },
    wgpu::VertexAttribute {
        offset: 16,
        shader_location: 7,
        format: wgpu::VertexFormat::Float32x4,
    },
    wgpu::VertexAttribute {
        offset: 32,
        shader_location: 8,
        format: wgpu::VertexFormat::Float32x4,
    },
    wgpu::VertexAttribute {
        offset: 48,
        shader_location: 9,
        format: wgpu::VertexFormat::Float32x4,
    },
    wgpu::VertexAttribute {
        offset: 64,
        shader_location: 10,
        format: wgpu::VertexFormat::Float32x4,
    },
    wgpu::VertexAttribute {
        offset: 80,
        shader_location: 11,
        format: wgpu::VertexFormat::Float32x4,
    },
    wgpu::VertexAttribute {
        offset: 96,
        shader_location: 12,
        format: wgpu::VertexFormat::Float32x4,
    },
    wgpu::VertexAttribute {
        offset: 112,
        shader_location: 13,
        format: wgpu::VertexFormat::Float32x4,
    },
    wgpu::VertexAttribute {
        offset: 128,
        shader_location: 14,
        format: wgpu::VertexFormat::Float32x4,
    },
    wgpu::VertexAttribute {
        offset: 144,
        shader_location: 15,
        format: wgpu::VertexFormat::Float32x4,
    },
];

/// The velocity pass's per-instance attributes: only the current
/// model matrix (offsets 0..64) and the previous frame's (offsets
/// 160..224), read from the SAME interleaved instance buffer as
/// the colour pass. The colour pass's attributes already fill all
/// 16 vertex locations (0..15), so the previous model cannot live
/// there — the velocity pass replays the geometry with this
/// 8-location layout instead (position at location 0 + these 8).
const VELOCITY_INSTANCE_ATTRIBUTES: &[wgpu::VertexAttribute] = &[
    wgpu::VertexAttribute {
        offset: 0,
        shader_location: 1,
        format: wgpu::VertexFormat::Float32x4,
    },
    wgpu::VertexAttribute {
        offset: 16,
        shader_location: 2,
        format: wgpu::VertexFormat::Float32x4,
    },
    wgpu::VertexAttribute {
        offset: 32,
        shader_location: 3,
        format: wgpu::VertexFormat::Float32x4,
    },
    wgpu::VertexAttribute {
        offset: 48,
        shader_location: 4,
        format: wgpu::VertexFormat::Float32x4,
    },
    wgpu::VertexAttribute {
        offset: 160,
        shader_location: 5,
        format: wgpu::VertexFormat::Float32x4,
    },
    wgpu::VertexAttribute {
        offset: 176,
        shader_location: 6,
        format: wgpu::VertexFormat::Float32x4,
    },
    wgpu::VertexAttribute {
        offset: 192,
        shader_location: 7,
        format: wgpu::VertexFormat::Float32x4,
    },
    wgpu::VertexAttribute {
        offset: 208,
        shader_location: 8,
        format: wgpu::VertexFormat::Float32x4,
    },
];

/// The vertex buffer layouts for the scene shader (per-vertex +
/// per-instance). One function so both `Renderer::new` and the
/// surface-format pipeline rebuild use the identical layouts.
fn vertex_buffer_layouts() -> [Option<wgpu::VertexBufferLayout<'static>>; 2] {
    [
        Some(wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Vertex>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: VERTEX_ATTRIBUTES,
        }),
        Some(wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Instance>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: INSTANCE_ATTRIBUTES,
        }),
    ]
}

/// The velocity pass's vertex buffer layouts: position only for
/// the per-vertex buffer (the velocity shader needs nothing else
/// from it) and the model/previous-model pair for the instance
/// buffer — same buffers, same strides as the colour pass, fewer
/// attributes. One function so `Renderer::new` builds the one
/// velocity pipeline set (its only target is [`VELOCITY_FORMAT`],
/// so it never depends on the colour format).
fn velocity_vertex_buffer_layouts() -> [Option<wgpu::VertexBufferLayout<'static>>; 2] {
    [
        Some(wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Vertex>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[wgpu::VertexAttribute {
                offset: 0,
                shader_location: 0,
                format: wgpu::VertexFormat::Float32x3,
            }],
        }),
        Some(wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Instance>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: VELOCITY_INSTANCE_ATTRIBUTES,
        }),
    ]
}

/// One colour-target pipeline per draw kind (quad / cube / overlay).
/// The headless path uses the `Rgba8UnormSrgb` set; a surface whose
/// format differs gets its own set (see
/// [`Renderer::create_presenter`]).
struct ColorPipelines {
    quad: wgpu::RenderPipeline,
    cube: wgpu::RenderPipeline,
    mesh_blend: wgpu::RenderPipeline,
    overlay: wgpu::RenderPipeline,
}

/// The motion-vector pipelines: one per draw kind that replays
/// scene geometry (quad / cube / mesh blend — the overlay has no
/// motion vector). Same shader and bind-group layout as the
/// colour pipelines, but `vs_velocity`/`fs_velocity` and a single
/// [`VELOCITY_FORMAT`] target; depth-tested against the scene
/// depth, depth write off. Built once in [`Renderer::new`]: the
/// only target is the velocity format, so no per-colour-format
/// set is ever needed.
struct VelocityPipelines {
    quad: wgpu::RenderPipeline,
    cube: wgpu::RenderPipeline,
    mesh_blend: wgpu::RenderPipeline,
}

struct VideoPipelines {
    bind_group_layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
}

/// Build one colour pipeline for `format` (same shader, same layout,
/// same vertex buffers; only the colour-target format and the depth
/// test differ). Used by [`Renderer::new`] (headless format) and by
/// [`Renderer::create_presenter`] (surface format). The fragment
/// stage is always `fs_main` (colour only): motion vectors are
/// written by the separate velocity pass
/// (`vs_velocity`/`fs_velocity`), not as a second colour target.
#[allow(clippy::too_many_arguments)]
fn make_color_pipeline(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    vertex_buffers: &[Option<wgpu::VertexBufferLayout<'_>>],
    label: &str,
    depth_tested: bool,
    blend: bool,
    depth_write_enabled: bool,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    let targets: Vec<Option<wgpu::ColorTargetState>> =
        vec![Some(wgpu::ColorTargetState {
            format,
            blend: blend.then_some(wgpu::BlendState::ALPHA_BLENDING),
            write_mask: wgpu::ColorWrites::ALL,
        })];
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            buffers: vertex_buffers,
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_main"),
            targets: &targets,
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: None,
            unclipped_depth: false,
            polygon_mode: wgpu::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: if depth_tested {
            Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth24Plus,
                depth_write_enabled: Some(depth_write_enabled),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            })
        } else {
            None
        },
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

/// Build one motion-vector pipeline: same shader and bind-group
/// layout as the colour pipelines, but `vs_velocity`/
/// `fs_velocity` and a single [`VELOCITY_FORMAT`] target, no
/// blending, depth-tested against the scene depth with depth
/// write off (the colour pass just wrote it). The vertex buffers
/// are the velocity layouts — position only + model/previous-model
/// — reading the same buffers the colour pass binds.
fn make_velocity_pipeline(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    vertex_buffers: &[Option<wgpu::VertexBufferLayout<'_>>],
    label: &str,
    blend: bool,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_velocity"),
            buffers: vertex_buffers,
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_velocity"),
            targets: &[Some(wgpu::ColorTargetState {
                format: VELOCITY_FORMAT,
                blend: blend.then_some(wgpu::BlendState::ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: None,
            unclipped_depth: false,
            polygon_mode: wgpu::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth24Plus,
            depth_write_enabled: Some(false),
            // LessEqual, not Less: the velocity pass replays the
            // identical geometry the colour pass just drew, so its
            // fragments sit at exactly the stored depth — Less
            // would reject every one of them and the velocity
            // texture would stay cleared.
            depth_compare: Some(wgpu::CompareFunction::LessEqual),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

fn make_video_pipelines(device: &wgpu::Device, format: wgpu::TextureFormat) -> VideoPipelines {
    let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("video-frame-bind-group-layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("video-frame-pipeline-layout"),
        bind_group_layouts: &[Some(&bind_group_layout)],
        immediate_size: 0,
    });
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("video-frame-shader"),
        source: wgpu::ShaderSource::Wgsl(include_str!("video_shader.wgsl").into()),
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("video-frame-pipeline"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: None,
            unclipped_depth: false,
            polygon_mode: wgpu::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });
    VideoPipelines {
        bind_group_layout,
        pipeline,
    }
}

/// The adapter strategies [`Renderer::new`] tries, in order. Each
/// entry is `(name, backends, force_fallback_adapter)`. Because wgpu
/// 30 has no per-request backend filter, `Renderer::new` creates an
/// instance scoped to each entry's backend set before requesting an adapter.
///
/// Backend preference — Vulkan first (Stanley's binding choice,
/// 2026-11-27): Vulkan is tried before DirectX 12 wherever it is
/// available, including on Windows; DX12 is only a fallback, and
/// hardware with neither falls back gracefully to GLES via the
/// any-backend fallback / GLES entries. This is the single source
/// of truth for the order: `Renderer::new` reads this list, and app
/// wiring can reuse/log it via [`preferred_backend_order`].
const PREFERRED_BACKEND_ORDER: &'static [(&'static str, wgpu::Backends, bool)] = &[
    ("vulkan", wgpu::Backends::VULKAN, false),
    ("vulkan/fallback", wgpu::Backends::VULKAN, true),
    ("dx12", wgpu::Backends::DX12, false),
    ("dx12/fallback", wgpu::Backends::DX12, true),
    ("any-backend/fallback", wgpu::Backends::all(), true),
    ("gles", wgpu::Backends::GL, false),
];

fn backend_instance_descriptor(backends: wgpu::Backends) -> wgpu::InstanceDescriptor {
    wgpu::InstanceDescriptor {
        backends,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    }
}

/// The adapter strategies [`Renderer::new`] tries, in order:
/// Vulkan (then Vulkan fallback), then DirectX 12 (then DX12
/// fallback), then any-backend fallback, then GLES. Vulkan is
/// preferred wherever it is available, including on Windows; DX12
/// is only a fallback. This returns the same list `Renderer::new`
/// uses — app wiring can reuse it (e.g. to log the order) instead
/// of duplicating it.
pub fn preferred_backend_order() -> &'static [(&'static str, wgpu::Backends, bool)] {
    PREFERRED_BACKEND_ORDER
}

/// A live presentation target: a wgpu surface bound to a native
/// window, configured at a size, counting the frames it presents.
///
/// Created by [`Renderer::create_presenter`] from raw window/display
/// handles and dropped when the window goes away — the surface must
/// never outlive the window behind the handles (see
/// `create_presenter`'s safety contract). Dropping a `Presenter`
/// destroys its swapchain; the [`Renderer`] itself is unaffected and
/// a new `Presenter` can be created for the next window.
#[derive(Debug)]
pub struct Presenter {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    /// Frames successfully presented so far. Exactly one per
    /// [`Renderer::render_presented`] call that returns `Ok(true)`.
    presents: u64,
}

impl Presenter {
    /// Current surface size in pixels.
    pub fn size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    /// The surface's colour format (the pipelines render into this).
    pub fn format(&self) -> wgpu::TextureFormat {
        self.config.format
    }

    /// Frames presented so far (see the struct docs).
    pub fn presents(&self) -> u64 {
        self.presents
    }
}

/// Perspective view for an offscreen render. `position`, `target`, and `up`
/// are world-space vectors; `vertical_fov_degrees` is the vertical field of
/// view. Near/far planes are positive world-space distances from the eye.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderCamera {
    pub position: [f32; 3],
    pub target: [f32; 3],
    pub up: [f32; 3],
    pub vertical_fov_degrees: f32,
    pub near_plane: f32,
    pub far_plane: f32,
}

impl Default for RenderCamera {
    fn default() -> Self {
        Self {
            position: [0.0, 3.5, 9.0],
            target: [0.0, 0.5, 0.0],
            up: [0.0, 1.0, 0.0],
            vertical_fov_degrees: 55.0,
            near_plane: 0.1,
            far_plane: 100.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum SceneProjection {
    Perspective { vertical_fov_degrees: f32 },
    Orthographic { vertical_height: f32 },
}

/// Internal camera representation used for standard scene rendering. The
/// public `RenderCamera` remains the unchanged perspective-only override API.
#[derive(Debug, Clone, Copy, PartialEq)]
struct SceneRenderCamera {
    position: [f32; 3],
    target: [f32; 3],
    up: [f32; 3],
    projection: SceneProjection,
    near_plane: f32,
    far_plane: f32,
}

impl From<RenderCamera> for SceneRenderCamera {
    fn from(camera: RenderCamera) -> Self {
        Self {
            position: camera.position,
            target: camera.target,
            up: camera.up,
            projection: SceneProjection::Perspective {
                vertical_fov_degrees: camera.vertical_fov_degrees,
            },
            near_plane: camera.near_plane,
            far_plane: camera.far_plane,
        }
    }
}

impl SceneRenderCamera {
    fn to_perspective(self) -> Result<RenderCamera> {
        let SceneProjection::Perspective {
            vertical_fov_degrees,
        } = self.projection
        else {
            bail!("selected scene camera is orthographic; RenderCamera is perspective-only");
        };
        Ok(RenderCamera {
            position: self.position,
            target: self.target,
            up: self.up,
            vertical_fov_degrees,
            near_plane: self.near_plane,
            far_plane: self.far_plane,
        })
    }

    fn view_projection(&self, aspect: f32) -> Result<Mat4> {
        let values = [self.position, self.target, self.up];
        if values.iter().flatten().any(|value| !value.is_finite()) {
            bail!("render camera vectors must contain only finite values");
        }
        if !self.near_plane.is_finite()
            || !self.far_plane.is_finite()
            || self.near_plane <= 0.0
            || self.far_plane <= self.near_plane
        {
            bail!("render camera planes must satisfy 0 < near_plane < far_plane");
        }
        if !aspect.is_finite() || aspect <= 0.0 {
            bail!("render camera aspect ratio must be finite and greater than zero");
        }
        let forward = [
            self.target[0] - self.position[0],
            self.target[1] - self.position[1],
            self.target[2] - self.position[2],
        ];
        let length = |vector: [f32; 3]| {
            (vector[0] * vector[0] + vector[1] * vector[1] + vector[2] * vector[2]).sqrt()
        };
        let forward_length = length(forward);
        let up_length = length(self.up);
        if !forward_length.is_finite()
            || !up_length.is_finite()
            || forward_length <= f32::MIN_POSITIVE
            || up_length <= f32::MIN_POSITIVE
        {
            bail!("render camera position/target and up direction must be non-degenerate");
        }
        let forward = forward.map(|component| component / forward_length);
        let up = self.up.map(|component| component / up_length);
        let right = [
            forward[1] * up[2] - forward[2] * up[1],
            forward[2] * up[0] - forward[0] * up[2],
            forward[0] * up[1] - forward[1] * up[0],
        ];
        if length(right) <= 1.0e-6 {
            bail!("render camera up direction must not be parallel to its view direction");
        }
        let projection = match self.projection {
            SceneProjection::Perspective {
                vertical_fov_degrees,
            } => {
                if !vertical_fov_degrees.is_finite()
                    || !(0.0 < vertical_fov_degrees && vertical_fov_degrees < 180.0)
                {
                    bail!("render camera vertical field of view must be between 0 and 180 degrees");
                }
                Mat4::perspective(
                    vertical_fov_degrees.to_radians(),
                    aspect,
                    self.near_plane,
                    self.far_plane,
                )
            }
            SceneProjection::Orthographic { vertical_height } => {
                if !vertical_height.is_finite() || vertical_height <= 0.0 {
                    bail!("render camera orthographic height must be finite and greater than zero");
                }
                let width = vertical_height * aspect;
                Mat4::orthographic_camera(
                    -width * 0.5,
                    width * 0.5,
                    vertical_height * 0.5,
                    -vertical_height * 0.5,
                    self.near_plane,
                    self.far_plane,
                )
            }
        };
        let view_proj = projection.mul(&Mat4::look_at(self.position, self.target, self.up));
        if view_proj.0.iter().any(|value| !value.is_finite()) {
            bail!("render camera parameters exceed the renderer's numeric range");
        }
        Ok(view_proj)
    }
}

/// Headless wgpu renderer: renders a [`Scene`] to offscreen RGBA pixels.
pub struct Renderer {
    /// Live DLSS session (NGX initialised + DLSS-G feature
    /// created), if DLSS is active. Declared FIRST so it drops
    /// before the wgpu device below (Rust drops fields in
    /// declaration order): the session's command pool + fence
    /// must be destroyed while the `VkDevice` is still alive.
    /// Non-wasm only — NGX has no wasm runtime.
    #[cfg(not(target_family = "wasm"))]
    dlss_session: Mutex<Option<DlssSession>>,
    /// Last DLSS activation / evaluate error, if any — the clear,
    /// step-naming message the editor and MCP surface to the
    /// user (see [`Renderer::dlss_error`]).
    #[cfg(not(target_family = "wasm"))]
    dlss_error: Mutex<Option<String>>,
    /// `(requested mode, width, height)` of the last failed DLSS
    /// activation. [`Renderer::resolve_frame_gen`] does not retry
    /// an activation with the same key — the failure is sticky
    /// until the mode or the size changes (or the user
    /// re-selects the mode, which clears it).
    #[cfg(not(target_family = "wasm"))]
    dlss_failed_key: Mutex<Option<(FrameGenMode, u32, u32)>>,
    /// Kept alive: the surface a [`Presenter`] wraps borrows its
    /// validity from this instance (dropping the instance would
    /// destroy the surface), and surface creation needs it.
    instance: wgpu::Instance,
    /// Kept for surface capability queries (`get_capabilities`).
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter_info: wgpu::AdapterInfo,
    /// Features the adapter exposes (drives ray-tracing detection).
    features: wgpu::Features,
    /// Frame-gen capability detected from the adapter info.
    frame_gen_caps: FrameGenCapability,
    /// What the construction-time FSR probe found on this device
    /// (see [`frame_gen::probe_fsr_support`]): `pipeline_ready`
    /// is `true` exactly when every chain pass could be created
    /// as a shader module on the actual device. `fsr_supported`
    /// in [`Self::frame_gen_caps`] mirrors it.
    fsr_support: FsrSupport,
    /// DLSS NGX runtime probe for this adapter (probed once at
    /// construction; see [`dlss::probe_dlss`]). Always
    /// `NoNvidiaGpu` on this VM. `LibraryLoaded` means the runtime
    /// is present — it does NOT mean frame generation runs.
    dlss_status: DlssStatus,
    /// Draw commands recorded by the most recent rendered frame, including
    /// a fullscreen video pass when one was requested.
    last_draw_calls: AtomicU32,
    /// Colour pipelines for the headless format
    /// (`Rgba8UnormSrgb`) — used by `render_to_image`.
    headless_pipelines: ColorPipelines,
    /// Motion-vector pipelines (one set only — their target is
    /// always [`VELOCITY_FORMAT`]).
    velocity_pipelines: VelocityPipelines,
    /// Depth-only pipeline for the tier-1 directional shadow map.
    shadow_pipeline: wgpu::RenderPipeline,
    quad_vertices: wgpu::Buffer,
    cube_vertices: wgpu::Buffer,
    /// Uploaded imported geometry, keyed by the scene object's asset path.
    mesh_cache: Mutex<HashMap<String, CachedGpuMesh>>,
    /// Uploaded sprite (PNG) textures, keyed by the sprite's asset
    /// path. Invalidated by content fingerprint on re-read.
    sprite_cache: Mutex<HashMap<String, CachedSpriteTexture>>,
    /// Lazily-built generic frame-interpolation compute pipeline
    /// + its bind group layout (see `interpolate_frames_gpu`).
    interp_pipeline: Mutex<Option<(wgpu::ComputePipeline, wgpu::BindGroupLayout)>>,
    /// Lazily-built REAL FSR 3 optical-flow prepare-luma compute
    /// pipeline + its bind group layout (see
    /// `fsr_optical_flow_prepare_luma`). The module is the vendored
    /// AMD shader (`vendor/fidelityfx/spv/`), not the generic
    /// interpolation shader above.
    fsr_prepare_luma_pipeline: Mutex<Option<(wgpu::ComputePipeline, wgpu::BindGroupLayout)>>,
    /// Frame-generation input state: previous-frame history,
    /// explicit exposure / jitter settings, and the latest
    /// produced snapshot (see [`FrameGenHistory`]).
    frame_gen: Mutex<FrameGenHistory>,
    /// Lazily-built depth-extract compute pipeline + its bind
    /// group layout (see [`frame_gen::DEPTH_EXTRACT_SHADER`]).
    depth_extract_pipeline: Mutex<Option<(wgpu::ComputePipeline, wgpu::BindGroupLayout)>>,
    /// Scene bind group layout (bindings 0–3: lighting uniforms,
    /// shadow uniforms, shadow map texture, comparison sampler).
    bind_group_layout: wgpu::BindGroupLayout,
    /// Material base-colour texture and sampler (group 1).
    texture_bind_group_layout: wgpu::BindGroupLayout,
    /// Opaque white fallback used by untextured primitives and overlays.
    white_texture: GpuTexture,
    /// Shadow-pass bind group layout (binding 0 only: light
    /// view-projection uniforms). Separate from the scene layout so
    /// the shadow pass never binds the shadow texture as sampled
    /// while rendering into it.
    shadow_bind_group_layout: wgpu::BindGroupLayout,
    /// Shader + scene pipeline layout, kept so a surface whose
    /// colour format is not `Rgba8UnormSrgb` can get its own
    /// pipeline set (see `create_presenter`).
    shader: wgpu::ShaderModule,
    scene_pipeline_layout: wgpu::PipelineLayout,
    /// Colour pipelines for the current surface format, when it
    /// differs from the headless format. `None` when no surface has
    /// needed a different format yet.
    surface_pipelines: Option<(wgpu::TextureFormat, ColorPipelines)>,
    /// Fullscreen video pipelines, cached separately for each target format.
    video_pipelines: Mutex<HashMap<wgpu::TextureFormat, VideoPipelines>>,
}

/// Frame-generation input state, kept behind a mutex on the
/// renderer: the previous frame's history (view-projection,
/// per-object model matrices, depth texture), the explicit
/// exposure / jitter settings, and the latest snapshot handed to
/// consumers (see [`frame_gen::FrameGenInputs`]).
struct FrameGenHistory {
    /// Index of the next frame to render (0-based).
    frame_index: u64,
    /// Previous frame's (jittered) view-projection matrix.
    prev_view_proj: Option<Mat4>,
    /// Previous frame's model matrix per drawn object id
    /// (scene objects + light gizmos, keyed by object id).
    prev_models: HashMap<String, Mat4>,
    /// Previous frame's extracted depth texture
    /// ([`frame_gen::DEPTH_FORMAT`]) and the size it was
    /// rendered at.
    prev_depth: Option<wgpu::Texture>,
    prev_depth_size: (u32, u32),
    /// Explicit exposure / pre-exposure uniform (default 1.0).
    exposure: f32,
    /// Whether sub-pixel camera jitter is applied (default off).
    jitter_enabled: bool,
    /// Game-loop frame-time override, when set.
    frame_time_override: Option<f32>,
    /// When the previous render began, for the measured frame time.
    last_render: Option<Instant>,
    /// Latest produced inputs, if any render has completed.
    latest: Option<FrameGenInputs>,
}

impl Default for FrameGenHistory {
    fn default() -> Self {
        Self {
            frame_index: 0,
            prev_view_proj: None,
            prev_models: HashMap::new(),
            prev_depth: None,
            prev_depth_size: (0, 0),
            exposure: 1.0,
            jitter_enabled: false,
            frame_time_override: None,
            last_render: None,
            latest: None,
        }
    }
}

/// One frame's frame-gen context: what `encode_scene_frame` needs
/// to write the velocity target (previous view-projection +
/// previous model matrices + exposure + jitter) and what
/// `frame_gen_finish` needs to snapshot the inputs (frame index,
/// frame time, camera planes). Built by `frame_gen_begin` from
/// the history at the start of a render; consumed by
/// `frame_gen_finish` after the encoder work is recorded.
struct FrameGenFrame {
    frame_index: u64,
    /// Jitter applied to this frame, in pixels (`[0, 0]` when off).
    jitter: [f32; 2],
    /// This frame's (jittered) view-projection.
    view_proj: Mat4,
    /// This frame's view-projection WITHOUT jitter (for the
    /// snapshot's `view_proj` — DLSS wants the unjittered matrix).
    view_proj_unjittered: Mat4,
    /// Previous frame's (jittered) view-projection; this frame's
    /// when there is no previous frame, so the velocity is zero.
    prev_view_proj: Mat4,
    /// Previous frame's model matrices by object id.
    prev_models: HashMap<String, Mat4>,
    exposure: f32,
    frame_time_seconds: f32,
    camera_near: f32,
    camera_far: f32,
    vertical_fov_degrees: Option<f32>,
}

impl FrameGenFrame {
    /// A context with no history: previous view-projection and
    /// previous models equal the current ones, so the velocity is
    /// exactly zero. Used by the stereo path, which renders eyes
    /// without frame-gen history (and never snapshots inputs, so
    /// the frame-time / camera values here are never exposed).
    fn neutral(view_proj: Mat4) -> Self {
        Self {
            frame_index: 0,
            jitter: [0.0, 0.0],
            view_proj,
            view_proj_unjittered: view_proj,
            prev_view_proj: view_proj,
            prev_models: HashMap::new(),
            exposure: 1.0,
            frame_time_seconds: 1.0 / 60.0,
            camera_near: 0.1,
            camera_far: 100.0,
            vertical_fov_degrees: None,
        }
    }
}

/// What `encode_scene_frame` recorded: the draw-call count plus
/// the model matrix of every drawn object (by object id), for the
/// next frame's velocity history.
struct EncodedSceneFrame {
    draw_calls: u32,
    models: Vec<(String, Mat4)>,
}

/// Previous model matrix for one drawn object: last frame's, or
/// the current one when the object is new / there is no previous
/// frame — so new objects have exactly zero velocity.
fn prev_model_for(prev_models: &HashMap<String, Mat4>, id: &str, current: Mat4) -> [f32; 16] {
    prev_models.get(id).map(|m| m.0).unwrap_or(current.0)
}

/// Activation-aware frame-gen resolution, from
/// [`Renderer::resolve_frame_gen`]: the scene's requested mode,
/// the mode actually in effect after the DLSS activation attempt
/// (and its fallback), and the clear activation error when DLSS
/// was requested but could not activate. `effective` is `None`
/// for plain rendering; `dlss_error` is `Some` only when DLSS
/// was attempted and failed.
#[derive(Debug, Clone)]
pub struct FrameGenResolution {
    pub requested: FrameGenMode,
    pub effective: Option<FrameGenMode>,
    pub dlss_error: Option<String>,
}

impl Renderer {
    /// Device limits for this renderer: wgpu's defaults, except
    /// `max_vertex_attributes` is raised to cover the scene
    /// vertex layout (`VERTEX_ATTRIBUTES` + `INSTANCE_ATTRIBUTES`:
    /// 6 per-vertex + 10 per-instance = 16, exactly the default
    /// limit — the previous-frame model matrix lives only in the
    /// instance buffer, read by the separate velocity pass's own
    /// layout, so the colour layout never exceeds 16). The
    /// request is clamped to what the adapter reports —
    /// requesting more than the adapter supports fails device
    /// creation outright.
    fn device_limits_for(adapter: &wgpu::Adapter) -> wgpu::Limits {
        let mut limits = wgpu::Limits::default();
        let needed = (VERTEX_ATTRIBUTES.len() + INSTANCE_ATTRIBUTES.len()) as u32;
        limits.max_vertex_attributes = limits
            .max_vertex_attributes
            .max(needed)
            .min(adapter.limits().max_vertex_attributes);
        limits
    }

    /// The FSR 3 features to request from `adapter`: the
    /// intersection of what the pipeline needs with what the
    /// adapter advertises. `SUBGROUP` gates the quad/elect
    /// patched passes, `MEMORY_DECORATION_COHERENT` lets the
    /// setup pass load unpatched (the patched copy loads without
    /// it), `PASSTHROUGH_SHADERS` gates the image-atomic
    /// passthrough passes, and `TEXTURE_ATOMIC` covers the
    /// storage-image atomics the passthrough shaders execute.
    /// Anything not advertised is simply not requested — FSR
    /// then stays off with the reason recorded by the probe
    /// ([`frame_gen::probe_fsr_support`]), never a crash.
    fn fsr_wanted_features(adapter: &wgpu::Adapter) -> wgpu::Features {
        adapter.features()
            & (wgpu::Features::SUBGROUP
                | wgpu::Features::MEMORY_DECORATION_COHERENT
                | wgpu::Features::PASSTHROUGH_SHADERS
                | wgpu::Features::TEXTURE_ATOMIC)
    }

    /// Request a device from `adapter`, asking for the
    /// experimental ray-tracing pipelines feature ONLY when the
    /// adapter reports it. Requesting it unconditionally would
    /// fail device creation on hardware without RT; requesting
    /// nothing at all made `rt_supported()` unable to ever be
    /// true. The returned features are exactly what was requested.
    ///
    /// The FSR 3 features ([`Self::fsr_wanted_features`]) are
    /// requested alongside, intersected with what the adapter
    /// advertises — a device without them still creates fine,
    /// and FSR then stays off with a recorded reason.
    fn request_device_with_rt(
        adapter: &wgpu::Adapter,
    ) -> Result<(wgpu::Device, wgpu::Queue, wgpu::Features)> {
        // Request the ray-tracing feature only when the adapter
        // reports it — and, when it does, pass the experimental
        // token wgpu 30 requires for any `EXPERIMENTAL_*`
        // feature: without it the device request fails with
        // "experimental features are not enabled" even on an
        // adapter that advertises the feature (lavapipe does).
        // SAFETY: the token only permits requesting the feature;
        // no ray-tracing pipeline API is ever called (tiers 2-4
        // are honestly scaffolded, no RT pipeline exists), so no
        // experimental API surface is exercised.
        let (mut wanted, experimental) = if adapter
            .features()
            .contains(wgpu::Features::EXPERIMENTAL_RAY_TRACING_PIPELINES)
        {
            (wgpu::Features::EXPERIMENTAL_RAY_TRACING_PIPELINES, unsafe {
                wgpu::ExperimentalFeatures::enabled()
            })
        } else {
            (
                wgpu::Features::empty(),
                wgpu::ExperimentalFeatures::disabled(),
            )
        };
        wanted |= Self::fsr_wanted_features(adapter);
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("stanbeyond-renderer-device"),
                required_features: wanted,
                required_limits: Self::device_limits_for(adapter),
                experimental_features: experimental,
                ..Default::default()
            }))?;
        Ok((device, queue, wanted))
    }

    /// Async version of [`Self::request_device_with_rt`] for
    /// runtimes where `pollster::block_on` cannot drive async
    /// WebGPU (notably the browser — see `Renderer::new_async`).
    /// Requests the FSR 3 features alongside, exactly as the
    /// sync version does.
    async fn request_device_with_rt_async(
        adapter: &wgpu::Adapter,
    ) -> Result<(wgpu::Device, wgpu::Queue, wgpu::Features)> {
        // Same experimental-token rule as
        // `request_device_with_rt` (see its comment): wgpu 30
        // rejects an `EXPERIMENTAL_*` feature request without
        // the token, even from an adapter that advertises it.
        let (mut wanted, experimental) = if adapter
            .features()
            .contains(wgpu::Features::EXPERIMENTAL_RAY_TRACING_PIPELINES)
        {
            (
                wgpu::Features::EXPERIMENTAL_RAY_TRACING_PIPELINES,
                // SAFETY: token only; no ray-tracing pipeline
                // API is ever called.
                unsafe { wgpu::ExperimentalFeatures::enabled() },
            )
        } else {
            (
                wgpu::Features::empty(),
                wgpu::ExperimentalFeatures::disabled(),
            )
        };
        wanted |= Self::fsr_wanted_features(adapter);
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("stanbeyond-renderer-device"),
                required_features: wanted,
                required_limits: Self::device_limits_for(adapter),
                experimental_features: experimental,
                ..Default::default()
            })
            .await?;
        Ok((device, queue, wanted))
    }

    /// Initialise a headless wgpu device. Tries adapter strategies
    /// in the order from [`preferred_backend_order`] (Vulkan first,
    /// then DX12, then fallback/GL) and returns the first that
    /// works. No window or surface is created.
    pub fn new() -> Result<Self> {
        // Single source of truth for the strategy order — do not
        // duplicate this list anywhere else.
        let strategies = preferred_backend_order();

        let mut last_err = String::new();
        let mut found: Option<(wgpu::Instance, wgpu::Adapter, wgpu::Device, wgpu::Queue)> = None;
        for (name, backends, force_fallback) in strategies {
            // `request_adapter` has no per-request backend filter;
            // restricting the instance is what makes this attempt
            // actually progress to the requested backend.
            let instance = wgpu::Instance::new(backend_instance_descriptor(*backends));
            let adapter =
                pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::default(),
                    compatible_surface: None,
                    force_fallback_adapter: *force_fallback,
                    apply_limit_buckets: false,
                }));
            let adapter = match adapter {
                Ok(adapter) => adapter,
                Err(e) => {
                    last_err = format!("{name}: {e}");
                    continue;
                }
            };
            match Self::request_device_with_rt(&adapter) {
                Ok((device, queue, _)) => {
                    found = Some((instance, adapter, device, queue));
                    break;
                }
                Err(e) => {
                    last_err = format!("{name}: device request failed: {e}");
                }
            }
        }

        let (instance, adapter, device, queue) = found.with_context(|| {
            format!("no wgpu adapter/device available headless; last error: {last_err}")
        })?;
        Self::from_parts(instance, adapter, device, queue)
    }

    /// Async version of [`Self::new`]: the same adapter
    /// strategies, but adapter/device requests are awaited instead
    /// of driven with `pollster::block_on`. This is the
    /// wasm32-compatible construction path — `pollster::block_on`
    /// cannot drive async WebGPU in a browser, so the web export
    /// awaits this constructor from JS. Identical device
    /// behaviour on native targets.
    pub async fn new_async() -> Result<Self> {
        let strategies = preferred_backend_order();
        let mut last_err = String::new();
        let mut found: Option<(wgpu::Instance, wgpu::Adapter, wgpu::Device, wgpu::Queue)> = None;
        for (name, backends, force_fallback) in strategies {
            let instance = wgpu::Instance::new(backend_instance_descriptor(*backends));
            let adapter = instance
                .request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::default(),
                    compatible_surface: None,
                    force_fallback_adapter: *force_fallback,
                    apply_limit_buckets: false,
                })
                .await;
            let adapter = match adapter {
                Ok(adapter) => adapter,
                Err(e) => {
                    last_err = format!("{name}: {e}");
                    continue;
                }
            };
            match Self::request_device_with_rt_async(&adapter).await {
                Ok((device, queue, _)) => {
                    found = Some((instance, adapter, device, queue));
                    break;
                }
                Err(e) => {
                    last_err = format!("{name}: device request failed: {e}");
                }
            }
        }
        let (instance, adapter, device, queue) = found.with_context(|| {
            format!("no wgpu adapter/device available headless; last error: {last_err}")
        })?;
        Self::from_parts(instance, adapter, device, queue)
    }

    /// Build a renderer from wgpu handles the caller already owns
    /// (instance + adapter + device + queue). The web export uses
    /// this: it creates its own instance/surface/adapter/device
    /// against the browser canvas (async, via the browser event
    /// loop) and hands the handles here so the renderer's surface
    /// path (`create_presenter` / `render_presented`) draws the
    /// scene. The caller keeps no obligations after the call —
    /// the renderer owns the handles from here on.
    pub fn from_device(
        instance: wgpu::Instance,
        adapter: wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
    ) -> Result<Self> {
        Self::from_parts(instance, adapter, device, queue)
    }

    /// Build the renderer's pipelines, caches and state from an
    /// already-open wgpu instance/adapter/device/queue. Shared
    /// by [`Self::new`], [`Self::new_async`] and
    /// [`Self::from_device`].
    fn from_parts(
        instance: wgpu::Instance,
        adapter: wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
    ) -> Result<Self> {
        let adapter_info = adapter.get_info();
        // Adapter features drive the lighting-tier resolution (ray
        // tracing) and the frame-gen capability detection.
        let features = adapter.features();
        // Construction-time FSR probe (creates every chain pass
        // as a shader module; see frame_gen::probe_fsr_support)
        // — its result is stored on the Renderer and feeds the
        // capability detection.
        let fsr_support =
            probe_fsr_support(&device, adapter_info.backend == wgpu::Backend::Vulkan);
        let frame_gen_caps = detect_capabilities(&adapter_info, &fsr_support);
        // One NGX probe at construction (dlopen + symbol
        // resolution only; nothing is retained, nothing is
        // initialised — no RTX hardware here to initialise on).
        let dlss_status = probe_dlss(frame_gen_caps.vendor);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("stanbeyond-shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });

        // Scene bind group layout: binding 0 = lighting uniforms,
        // binding 1 = shadow uniforms, binding 2 = directional
        // shadow map texture, binding 3 = comparison sampler,
        // binding 4 = omni (point/spot cube) shadow map texture,
        // binding 5 = its comparison sampler, binding 6 =
        // frame-gen uniforms (previous view-projection + resolution
        // + exposure + jitter; see frame_gen::FrameGenUniforms).
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene-bind-group-layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::Cube,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 6,
                    visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });

        let texture_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("material-texture-bind-group-layout"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 3,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 4,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 5,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            });
        let white_texture = create_gpu_texture(
            &device,
            &queue,
            &texture_bind_group_layout,
            1,
            1,
            &[255, 255, 255, 255],
            ImportedSampler::default(),
        )?;

        // Shadow-pass bind group layout: binding 0 only (light
        // view-projection). The shadow pass has no fragment shader
        // and must not bind the shadow map it renders into.
        let shadow_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("shadow-bind-group-layout"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                }],
            });

        let scene_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("stanbeyond-pipeline-layout"),
                bind_group_layouts: &[Some(&bind_group_layout), Some(&texture_bind_group_layout)],
                immediate_size: 0,
            });
        let shadow_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("shadow-pipeline-layout"),
                bind_group_layouts: &[
                    Some(&shadow_bind_group_layout),
                    Some(&texture_bind_group_layout),
                ],
                immediate_size: 0,
            });

        let vertex_buffers = vertex_buffer_layouts();

        let headless_format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let headless_pipelines = ColorPipelines {
            quad: make_color_pipeline(
                &device,
                &shader,
                &scene_pipeline_layout,
                &vertex_buffers,
                "quad-pipeline",
                true,
                true,
                true,
                headless_format,
            ),
            cube: make_color_pipeline(
                &device,
                &shader,
                &scene_pipeline_layout,
                &vertex_buffers,
                "cube-pipeline",
                true,
                false,
                true,
                headless_format,
            ),
            mesh_blend: make_color_pipeline(
                &device,
                &shader,
                &scene_pipeline_layout,
                &vertex_buffers,
                "mesh-blend-pipeline",
                true,
                true,
                false,
                headless_format,
            ),
            // The overlay pipeline uses the same shader (fs_main
            // declares the shadow bindings), so it needs the scene
            // layout too — its bind group carries dummy shadow
            // resources. No depth test: UI overlay rects always draw
            // on top of the scene frame.
            overlay: make_color_pipeline(
                &device,
                &shader,
                &scene_pipeline_layout,
                &vertex_buffers,
                "overlay-pipeline",
                false,
                false,
                false,
                headless_format,
            ),
        };

        // The velocity pipelines are built once here: their only
        // target is VELOCITY_FORMAT, so they never depend on the
        // colour format and no surface-format set is needed.
        let velocity_buffers = velocity_vertex_buffer_layouts();
        let velocity_pipelines = VelocityPipelines {
            quad: make_velocity_pipeline(
                &device,
                &shader,
                &scene_pipeline_layout,
                &velocity_buffers,
                "velocity-quad-pipeline",
                true,
            ),
            cube: make_velocity_pipeline(
                &device,
                &shader,
                &scene_pipeline_layout,
                &velocity_buffers,
                "velocity-cube-pipeline",
                false,
            ),
            mesh_blend: make_velocity_pipeline(
                &device,
                &shader,
                &scene_pipeline_layout,
                &velocity_buffers,
                "velocity-mesh-blend-pipeline",
                true,
            ),
        };

        // Tier-1 shadow pass: alpha-tested fragment stage discards the
        // transparent texels of MASK materials before writing depth.
        let shadow_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("shadow-pipeline"),
            layout: Some(&shadow_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &vertex_buffers,
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_shadow"),
                targets: &[],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let quad_vertices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("quad-vertices"),
            contents: bytemuck::cast_slice(QUAD_VERTICES),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let cube_vertices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("cube-vertices"),
            contents: bytemuck::cast_slice(CUBE_VERTICES),
            usage: wgpu::BufferUsages::VERTEX,
        });

        Ok(Self {
            #[cfg(not(target_family = "wasm"))]
            dlss_session: Mutex::new(None),
            #[cfg(not(target_family = "wasm"))]
            dlss_error: Mutex::new(None),
            #[cfg(not(target_family = "wasm"))]
            dlss_failed_key: Mutex::new(None),
            instance,
            adapter,
            device,
            queue,
            adapter_info,
            features,
            frame_gen_caps,
            fsr_support,
            dlss_status,
            last_draw_calls: AtomicU32::new(0),
            headless_pipelines,
            velocity_pipelines,
            shadow_pipeline,
            quad_vertices,
            cube_vertices,
            mesh_cache: Mutex::new(HashMap::new()),
            sprite_cache: Mutex::new(HashMap::new()),
            interp_pipeline: Mutex::new(None),
            fsr_prepare_luma_pipeline: Mutex::new(None),
            frame_gen: Mutex::new(FrameGenHistory::default()),
            depth_extract_pipeline: Mutex::new(None),
            bind_group_layout,
            texture_bind_group_layout,
            white_texture,
            shadow_bind_group_layout,
            shader,
            scene_pipeline_layout,
            surface_pipelines: None,
            video_pipelines: Mutex::new(HashMap::new()),
        })
    }

    /// Info about the adapter this renderer is running on
    /// (name, backend, device type) — useful for diagnostics and tests.
    pub fn adapter_info(&self) -> &wgpu::AdapterInfo {
        &self.adapter_info
    }

    /// Device limits negotiated for this renderer's wgpu device.
    /// These are device limits, not a measurement of allocated memory.
    pub fn device_limits(&self) -> wgpu::Limits {
        self.device.limits()
    }

    /// Number of GPU draw commands recorded for the most recent frame.
    /// This counts scene, shadow, and UI overlay draws, not objects.
    pub fn last_draw_calls(&self) -> u32 {
        self.last_draw_calls.load(Ordering::Relaxed)
    }

    /// True when the adapter exposes wgpu's experimental ray-tracing
    /// pipelines feature. This reports hardware/backend capability only;
    /// it does not mean this renderer has an RT pipeline implemented.
    pub fn rt_supported(&self) -> bool {
        lighting::ray_tracing_supported(self.features)
    }

    /// The lighting tier actually rendered for this scene. Tiers 2–4
    /// remain on raster until real ray-tracing paths are implemented.
    pub fn effective_lighting_tier(&self, scene: &Scene) -> LightingTier {
        effective_tier(scene.lighting_quality, self.features)
    }

    /// Hardware's theoretical tier for this scene, based on adapter
    /// features. This is diagnostic only and may exceed the active render
    /// tier; use [`Renderer::effective_lighting_tier`] for what is drawn.
    pub fn hardware_lighting_tier(&self, scene: &Scene) -> LightingTier {
        lighting::hardware_tier(scene.lighting_quality, self.features)
    }

    /// The frame-generation capability detected from the adapter
    /// info (vendor real; `fsr_supported` true exactly when the
    /// construction-time probe could create every FSR chain pass
    /// on the device, `dlss_supported` true on desktop
    /// Windows/Linux x86_64 — "plumbing complete and selectable",
    /// not a hardware claim; see [`frame_gen`]).
    pub fn frame_gen_capabilities(&self) -> FrameGenCapability {
        self.frame_gen_caps
    }

    /// What the construction-time FSR probe found on this device
    /// (see [`frame_gen::probe_fsr_support`]): whether the full
    /// pipeline is loadable (`pipeline_ready`), which features
    /// the device granted, and — when it is not ready — the exact
    /// reasons in `unavailable_reasons`. The editor surfaces
    /// these reasons instead of a bare "unsupported".
    pub fn fsr_support(&self) -> &FsrSupport {
        &self.fsr_support
    }

    /// The frame-gen mode actually in effect for this scene
    /// (`Scene.frame_gen` resolved against the detected capability).
    /// `None` = plain rendering. This is the PURE capability
    /// resolver — it does not activate anything and never fails.
    /// Use [`Renderer::resolve_frame_gen`] for the
    /// activation-aware resolution (DLSS attempts activation and
    /// falls back with a clear error on failure).
    pub fn effective_frame_gen(&self, scene: &Scene) -> Option<FrameGenMode> {
        FrameGenState::new(scene.frame_gen, self.frame_gen_caps).effective()
    }

    /// The DLSS NGX runtime probe for this adapter (see
    /// [`dlss::DlssStatus`]). `NoNvidiaGpu` on this VM; on an
    /// NVIDIA machine it reports whether the vendored NGX
    /// DLSS-G runtime could be loaded. `LibraryLoaded` means the
    /// runtime is present — frame generation activates when DLSS
    /// is selected, via [`Renderer::resolve_frame_gen`].
    pub fn dlss_status(&self) -> DlssStatus {
        self.dlss_status
    }

    /// Capability-aware frame-gen dropdown options for the
    /// editor: one entry per [`FrameGenMode`] with an honest
    /// label and a `supported` flag. FSR is supported exactly
    /// when the construction-time probe found the full pipeline
    /// loadable on this adapter ([`Renderer::fsr_support`]) and
    /// must be shown disabled otherwise — never as a working
    /// mode where it cannot run. DLSS is selectable wherever the
    /// capability says so; the note carries the real NGX probe
    /// status ([`Renderer::dlss_status`]) and the activation-time
    /// fallback. The last activation error, if any, is in
    /// [`Renderer::dlss_error`].
    pub fn frame_gen_options(&self) -> Vec<FrameGenOption> {
        frame_gen_options(self.frame_gen_caps, self.dlss_status)
    }

    /// The raw Vulkan host the NGX session needs: the handles
    /// out of [`Renderer::vulkan_handles`] plus the raw queue
    /// the dedicated NGX command buffers submit on. `None`
    /// when the renderer is not on the Vulkan backend (or on
    /// wasm) — activation then fails as
    /// [`DlssError::NotVulkanBackend`] instead of receiving
    /// bogus handles.
    #[cfg(not(target_family = "wasm"))]
    fn dlss_host(&self) -> Option<DlssHost> {
        let handles = self.vulkan_handles()?;
        // SAFETY: `as_hal` only hands out a reference to the HAL
        // device this renderer owns; `raw_queue` copies the
        // queue handle value out — nothing is moved or freed.
        let hal_device = unsafe { self.device.as_hal::<wgpu::hal::api::Vulkan>() }?;
        Some(DlssHost {
            handles,
            queue: hal_device.raw_queue(),
        })
    }

    /// Activate DLSS at `width` x `height` (backbuffer format
    /// as a raw `VkFormat` value — 43 = `R8G8B8A8_SRGB`, the
    /// headless colour format). Runs the whole state machine —
    /// core load → NGX init → requirements → parameters →
    /// feature creation — via [`DlssSession::activate`]. On
    /// success the session is stored and any recorded error is
    /// cleared. On ANY failure the error (naming the step and
    /// the reason) is recorded in [`Renderer::dlss_error`], the
    /// failed key is set so
    /// [`Renderer::resolve_frame_gen`] does not retry it, and
    /// the failure is returned — never a panic, never a silent
    /// pretend-DLSS. An existing session at a different size is
    /// deactivated first.
    #[cfg(not(target_family = "wasm"))]
    pub fn dlss_activate(
        &self,
        width: u32,
        height: u32,
        backbuffer_format_vk: u32,
    ) -> Result<(), String> {
        let host = self.dlss_host().ok_or_else(|| {
            let e = DlssError::NotVulkanBackend.to_string();
            self.record_dlss_error(&e);
            e
        })?;
        // SAFETY: `as_hal` only hands out a reference to the HAL
        // device this renderer owns; the session clones the
        // `ash::Device` (function pointers + handle, no
        // ownership) and must drop before the renderer does.
        let hal_device = unsafe { self.device.as_hal::<wgpu::hal::api::Vulkan>() }
            .ok_or_else(|| {
                let e = DlssError::NotVulkanBackend.to_string();
                self.record_dlss_error(&e);
                e
            })?;
        let raw_device = hal_device.raw_device();
        self.dlss_deactivate();
        match DlssSession::activate(
            &host,
            raw_device,
            &ngx_data_path(),
            width,
            height,
            backbuffer_format_vk,
        ) {
            Ok(session) => {
                *self
                    .dlss_session
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(session);
                *self
                    .dlss_error
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
                *self
                    .dlss_failed_key
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
                Ok(())
            }
            Err(e) => {
                let message = e.to_string();
                self.record_dlss_error(&message);
                Err(message)
            }
        }
    }

    /// Record a DLSS error message (and leave the failed key
    /// for the caller to set — `dlss_activate` sets it from the
    /// attempted mode/size; `dlss_evaluate` does not touch it,
    /// since a failed frame is not a failed activation).
    #[cfg(not(target_family = "wasm"))]
    fn record_dlss_error(&self, message: &str) {
        *self
            .dlss_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(message.to_string());
    }

    /// Deactivate DLSS: tear the session down (release feature
    /// → destroy parameters → NGX shutdown) and clear the
    /// recorded error and the failed key, so a later
    /// re-selection retries activation fresh. A no-op when no
    /// session is active.
    #[cfg(not(target_family = "wasm"))]
    pub fn dlss_deactivate(&self) {
        let session = self
            .dlss_session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(session) = session {
            session.deactivate();
        }
        *self
            .dlss_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .dlss_failed_key
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    /// True when a DLSS session is live (NGX initialised +
    /// feature created). This is the "DLSS is running" signal —
    /// never the probe, never the capability flag.
    #[cfg(not(target_family = "wasm"))]
    pub fn dlss_active(&self) -> bool {
        self.dlss_session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .is_some_and(|session| session.is_ready())
    }

    /// True when a DLSS session is live at exactly this size.
    #[cfg(not(target_family = "wasm"))]
    fn dlss_active_for(&self, width: u32, height: u32) -> bool {
        self.dlss_session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .is_some_and(|session| session.is_ready() && session.matches_size(width, height))
    }

    /// The last DLSS activation / evaluate error, if any — the
    /// clear, step-naming message the editor and MCP surface to
    /// the user. `None` when DLSS is active or was never
    /// attempted (or when the mode was switched away, which
    /// clears it).
    #[cfg(not(target_family = "wasm"))]
    pub fn dlss_error(&self) -> Option<String> {
        self.dlss_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// No DLSS runtime exists on wasm — never active, never an
    /// error.
    #[cfg(target_family = "wasm")]
    pub fn dlss_active(&self) -> bool {
        false
    }

    /// No DLSS runtime exists on wasm — never an error.
    #[cfg(target_family = "wasm")]
    pub fn dlss_error(&self) -> Option<String> {
        None
    }

    /// Evaluate one rendered frame through DLSS: the per-frame
    /// call site for the active session. `inputs` is the
    /// frame's [`DlssFrameInputs`] (built by
    /// [`FrameGenInputs::to_dlss_inputs`]); the caller must
    /// keep the backing textures/views alive for the call.
    /// On success the interpolated frame is in the output the
    /// inputs named. On failure the error is recorded in
    /// [`Renderer::dlss_error`] and returned; a
    /// `FeatureNotFound` / `NotInitialized` result also drops
    /// the session (the feature is gone — only re-activation
    /// brings it back), any other failure keeps the session
    /// for retry and the caller presents the real frame.
    /// `Err` without a session means DLSS is not active — call
    /// [`Renderer::resolve_frame_gen`] first.
    #[cfg(not(target_family = "wasm"))]
    pub fn dlss_evaluate(&self, inputs: &DlssFrameInputs) -> Result<(), String> {
        let mut guard = self
            .dlss_session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(session) = guard.as_mut() else {
            return Err(DlssError::NotActive.to_string());
        };
        match session.evaluate(inputs) {
            Ok(()) => Ok(()),
            Err(e) => {
                let message = e.to_string();
                let feature_gone = matches!(
                    e,
                    DlssError::EvaluateFailed(code)
                        if code == dlss::NGX_FAIL_FEATURE_NOT_FOUND
                            || code == dlss::NGX_FAIL_NOT_INITIALIZED
                );
                if feature_gone {
                    // Drop the dead session (its Drop tears NGX
                    // down); the next resolve re-activates.
                    let session = guard.take().expect("session was Some");
                    drop(guard);
                    session.deactivate();
                } else {
                    drop(guard);
                }
                self.record_dlss_error(&message);
                Err(message)
            }
        }
    }

    /// Activation-aware frame-gen resolution for this scene at
    /// `width` x `height`: the pure capability resolution, plus
    /// the DLSS activation attempt and its fallback.
    ///
    /// * Requested DLSS (forced, or Auto resolving to it):
    ///   activate when no session is live at this size (a
    ///   failed activation with the same mode + size is NOT
    ///   retried — the recorded error is returned instead).
    ///   Success → `effective` is `Dlss`. Failure → the clear
    ///   error is in `dlss_error`, and `effective` falls back
    ///   to FSR when the mode is Auto and FSR is proven, else
    ///   `None` (plain rendering).
    /// * Anything else: the pure resolution, and any live DLSS
    ///   session is deactivated (the mode was switched away).
    ///
    /// `backbuffer_format_vk` is the headless colour format
    /// (43 = `R8G8B8A8_SRGB`); a create-time format mismatch
    /// surfaces as a clear NGX error, never a silent fallback
    /// to a wrong format.
    #[cfg(not(target_family = "wasm"))]
    pub fn resolve_frame_gen(
        &self,
        scene: &Scene,
        width: u32,
        height: u32,
    ) -> FrameGenResolution {
        use engine_core::frame_gen_for_mode;
        let requested = scene.frame_gen;
        let resolved = frame_gen_for_mode(requested, self.frame_gen_caps);
        match resolved {
            Some(FrameGenMode::Dlss) => {
                if self.dlss_active_for(width, height) {
                    return FrameGenResolution {
                        requested,
                        effective: Some(FrameGenMode::Dlss),
                        dlss_error: None,
                    };
                }
                let failed_key = self
                    .dlss_failed_key
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if *failed_key == Some((requested, width, height)) {
                    return FrameGenResolution {
                        requested,
                        effective: if requested == FrameGenMode::Auto
                            && self.frame_gen_caps.fsr_supported
                        {
                            Some(FrameGenMode::Fsr)
                        } else {
                            None
                        },
                        dlss_error: self.dlss_error(),
                    };
                }
                drop(failed_key);
                // 43 = VK_FORMAT_R8G8B8A8_SRGB, the headless
                // colour format (see `DlssSession::activate`).
                match self.dlss_activate(width, height, 43) {
                    Ok(()) => FrameGenResolution {
                        requested,
                        effective: Some(FrameGenMode::Dlss),
                        dlss_error: None,
                    },
                    Err(message) => {
                        *self
                            .dlss_failed_key
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                            Some((requested, width, height));
                        FrameGenResolution {
                            requested,
                            effective: if requested == FrameGenMode::Auto
                                && self.frame_gen_caps.fsr_supported
                            {
                                Some(FrameGenMode::Fsr)
                            } else {
                                None
                            },
                            dlss_error: Some(message),
                        }
                    }
                }
            }
            other => {
                self.dlss_deactivate();
                FrameGenResolution {
                    requested,
                    effective: other,
                    dlss_error: None,
                }
            }
        }
    }

    /// Activation-aware frame-gen resolution on wasm: no NGX
    /// runtime exists, so this is the pure capability
    /// resolution (always `None` — `dlss_supported` is false
    /// off desktop x86_64).
    #[cfg(target_family = "wasm")]
    pub fn resolve_frame_gen(
        &self,
        scene: &Scene,
        _width: u32,
        _height: u32,
    ) -> FrameGenResolution {
        use engine_core::frame_gen_for_mode;
        FrameGenResolution {
            requested: scene.frame_gen,
            effective: frame_gen_for_mode(scene.frame_gen, self.frame_gen_caps),
            dlss_error: None,
        }
    }

    /// The latest frame-generation inputs, produced by the most
    /// recent render ([`FrameGenInputs`]: motion vectors, current
    /// + previous depth, HUD-less colour, exposure, jitter, frame
    /// time). `None` until the first render completes. The
    /// textures are handles to GPU resources owned by the
    /// renderer; their contents are produced by the work the
    /// render submitted, in queue order — a consumer that samples
    /// them must run after that submission (same queue, or a
    /// later submission), as the DLSS/FSR passes do.
    pub fn frame_gen_inputs(&self) -> Option<FrameGenInputs> {
        self.frame_gen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .latest
            .clone()
    }

    /// The explicit exposure / pre-exposure value (default 1.0).
    /// The engine has no exposure concept, so this is a chosen
    /// uniform, never a measured value — see [`FrameGenInputs`].
    pub fn exposure(&self) -> f32 {
        self.frame_gen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .exposure
    }

    /// Set the exposure / pre-exposure value the next render
    /// reports in [`FrameGenInputs::exposure`] and uploads to the
    /// frame-gen uniforms. Non-finite or non-positive values are
    /// ignored (the previous value stays); values are clamped to
    /// `[1e-4, 1e4]`.
    pub fn set_exposure(&self, exposure: f32) {
        if !exposure.is_finite() || exposure <= 0.0 {
            return;
        }
        self.frame_gen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .exposure = exposure.clamp(1e-4, 1e4);
    }

    /// Whether sub-pixel camera jitter is applied to renders
    /// (default off — jitter shifts every rendered pixel by a
    /// sub-pixel amount, so it stays off unless a DLSS/FSR
    /// consumer needs it).
    pub fn jitter_enabled(&self) -> bool {
        self.frame_gen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .jitter_enabled
    }

    /// Enable or disable sub-pixel camera jitter. When enabled,
    /// each render applies the deterministic Halton(2, 3) offset
    /// for its frame index ([`frame_gen::halton_jitter`]) to the
    /// projection and reports it in [`FrameGenInputs::jitter`].
    pub fn set_jitter_enabled(&self, enabled: bool) {
        self.frame_gen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .jitter_enabled = enabled;
    }

    /// Override the frame time the next renders report in
    /// [`FrameGenInputs::frame_time_seconds`] with the game loop's
    /// own delta (seconds). Non-finite or negative values are
    /// ignored. The override persists until
    /// [`Renderer::use_measured_frame_time`] clears it.
    pub fn set_frame_time_seconds(&self, seconds: f32) {
        if !seconds.is_finite() || seconds <= 0.0 {
            return;
        }
        self.frame_gen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .frame_time_override = Some(seconds);
    }

    /// Clear the [`Renderer::set_frame_time_seconds`] override:
    /// frame time goes back to the renderer's own measurement
    /// (wall time between renders, `1/60` s for the first frame).
    pub fn use_measured_frame_time(&self) {
        self.frame_gen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .frame_time_override = None;
    }

    /// Build one frame's frame-gen context from the history, at
    /// the start of a render: the jitter for this frame index
    /// (when enabled), the jittered view-projection, the previous
    /// frame's view-projection and model matrices, and the frame
    /// time. Does not advance the frame index — that happens in
    /// [`Renderer::frame_gen_finish`], so a failed render does
    /// not consume a frame index.
    fn frame_gen_begin(
        &self,
        camera: &SceneRenderCamera,
        view_proj: Mat4,
        width: u32,
        height: u32,
    ) -> FrameGenFrame {
        let mut history = self
            .frame_gen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        let frame_time_seconds = match history.frame_time_override {
            Some(seconds) => seconds,
            None => match history.last_render {
                // Floor of 1e-4 s: back-to-back renders can measure
                // a zero interval on a coarse clock, and a zero
                // frame time is meaningless downstream (DLSS
                // validation rejects it).
                Some(previous) => now
                    .duration_since(previous)
                    .as_secs_f32()
                    .max(1e-4),
                // First frame: the conventional 1/60 s fallback,
                // documented as such — not a measurement.
                None => 1.0 / 60.0,
            },
        };
        history.last_render = Some(now);
        let jitter = if history.jitter_enabled {
            halton_jitter(history.frame_index)
        } else {
            [0.0, 0.0]
        };
        let jittered = Mat4(apply_jitter_to_view_proj(view_proj.0, jitter, width, height));
        let vertical_fov_degrees = match camera.projection {
            SceneProjection::Perspective {
                vertical_fov_degrees,
            } => Some(vertical_fov_degrees),
            SceneProjection::Orthographic { .. } => None,
        };
        FrameGenFrame {
            frame_index: history.frame_index,
            jitter,
            view_proj: jittered,
            view_proj_unjittered: view_proj,
            prev_view_proj: history.prev_view_proj.unwrap_or(jittered),
            prev_models: history.prev_models.clone(),
            exposure: history.exposure,
            frame_time_seconds,
            camera_near: camera.near_plane,
            camera_far: camera.far_plane,
            vertical_fov_degrees,
        }
    }

    /// Finish one frame's frame-gen inputs: encode the
    /// depth-extract compute pass (main depth attachment ->
    /// `R32Float`), then snapshot the inputs and roll the history
    /// forward (this frame's view-projection and model matrices
    /// become the next frame's "previous", this frame's depth
    /// becomes the next frame's previous depth, frame index + 1).
    /// Must be called with the render's encoder before submit.
    #[allow(clippy::too_many_arguments)]
    fn frame_gen_finish(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        frame: FrameGenFrame,
        models: Vec<(String, Mat4)>,
        depth_view: &wgpu::TextureView,
        hudless: &wgpu::Texture,
        velocity: &wgpu::Texture,
        colour_format: wgpu::TextureFormat,
        width: u32,
        height: u32,
    ) -> Result<()> {
        let depth_current = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("frame-gen-depth-current"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH_FORMAT,
            usage: wgpu::TextureUsages::STORAGE_BINDING
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let (pipeline, layout) = {
            let mut cache = self
                .depth_extract_pipeline
                .lock()
                .map_err(|_| anyhow::anyhow!("depth-extract pipeline cache poisoned"))?;
            match &*cache {
                Some(cached) => cached.clone(),
                None => {
                    let shader =
                        self.device
                            .create_shader_module(wgpu::ShaderModuleDescriptor {
                                label: Some("frame-gen-depth-extract-shader"),
                                source: wgpu::ShaderSource::Wgsl(
                                    DEPTH_EXTRACT_SHADER.into(),
                                ),
                            });
                    let layout = self
                        .device
                        .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                            label: Some("frame-gen-depth-extract-bind-group-layout"),
                            entries: &[
                                wgpu::BindGroupLayoutEntry {
                                    binding: 0,
                                    visibility: wgpu::ShaderStages::COMPUTE,
                                    ty: wgpu::BindingType::Texture {
                                        sample_type: wgpu::TextureSampleType::Depth,
                                        view_dimension: wgpu::TextureViewDimension::D2,
                                        multisampled: false,
                                    },
                                    count: None,
                                },
                                wgpu::BindGroupLayoutEntry {
                                    binding: 1,
                                    visibility: wgpu::ShaderStages::COMPUTE,
                                    ty: wgpu::BindingType::StorageTexture {
                                        access: wgpu::StorageTextureAccess::WriteOnly,
                                        format: DEPTH_FORMAT,
                                        view_dimension: wgpu::TextureViewDimension::D2,
                                    },
                                    count: None,
                                },
                            ],
                        });
                    let pipeline_layout =
                        self.device
                            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                                label: Some("frame-gen-depth-extract-pipeline-layout"),
                                bind_group_layouts: &[Some(&layout)],
                                immediate_size: 0,
                            });
                    let pipeline =
                        self.device
                            .create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                                label: Some("frame-gen-depth-extract-pipeline"),
                                layout: Some(&pipeline_layout),
                                module: &shader,
                                entry_point: Some("main"),
                                compilation_options: Default::default(),
                                cache: None,
                            });
                    let built = (pipeline, layout);
                    *cache = Some(built.clone());
                    built
                }
            }
        };
        let depth_current_view =
            depth_current.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("frame-gen-depth-extract-bind-group"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(depth_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&depth_current_view),
                },
            ],
        });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("frame-gen-depth-extract-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.dispatch_workgroups(width.div_ceil(8), height.div_ceil(8), 1);
        }
        let mut history = self
            .frame_gen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Previous depth: last frame's, when it exists at this
        // size; otherwise the current depth (the "no previous
        // frame means no motion" convention — same as velocity).
        let depth_previous = match &history.prev_depth {
            Some(previous)
                if history.prev_depth_size == (width, height) =>
            {
                previous.clone()
            }
            _ => depth_current.clone(),
        };
        history.prev_depth = Some(depth_current.clone());
        history.prev_depth_size = (width, height);
        history.prev_view_proj = Some(frame.view_proj);
        history.prev_models = models.into_iter().collect();
        history.frame_index = frame.frame_index + 1;
        history.latest = Some(FrameGenInputs {
            width,
            height,
            frame_index: frame.frame_index,
            velocity: velocity.clone(),
            depth_current,
            depth_previous,
            hudless_colour: hudless.clone(),
            colour_format,
            exposure: frame.exposure,
            jitter: frame.jitter,
            frame_time_seconds: frame.frame_time_seconds,
            camera_near: frame.camera_near,
            camera_far: frame.camera_far,
            vertical_fov_degrees: frame.vertical_fov_degrees,
            view_proj: frame.view_proj_unjittered.0,
            prev_view_proj: frame.prev_view_proj.0,
        });
        Ok(())
    }

    /// Blit one texture onto a colour target with a fullscreen
    /// triangle (the video pipeline machinery, nearest sampler —
    /// a 1:1 copy, no filtering). Used to composite the HUD-less
    /// scene texture onto the presented target before the UI
    /// overlay pass. Sampling an sRGB texture and writing to an
    /// sRGB target round-trips through the sRGB transfer
    /// function; the existing pixel tests pin the result.
    fn blit_texture(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        src: &wgpu::Texture,
        dst_view: &wgpu::TextureView,
        dst_format: wgpu::TextureFormat,
    ) -> Result<()> {
        let src_view = src.create_view(&wgpu::TextureViewDescriptor::default());
        let sampler = self.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("frame-gen-blit-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });
        let mut cache = self
            .video_pipelines
            .lock()
            .map_err(|_| anyhow::anyhow!("video pipeline cache poisoned"))?;
        let pipelines = cache
            .entry(dst_format)
            .or_insert_with(|| make_video_pipelines(&self.device, dst_format));
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("frame-gen-blit-bind-group"),
            layout: &pipelines.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&src_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("frame-gen-blit-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: dst_view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            depth_stencil_attachment: None,
            occlusion_query_set: None,
            timestamp_writes: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&pipelines.pipeline);
        pass.set_bind_group(0, &bind_group, &[]);
        pass.draw(0..3, 0..1);
        Ok(())
    }

    /// Capability-aware RT-quality dropdown options for the
    /// editor: one entry per [`engine_core::QualityMode`] with an honest
    /// label and a `supported` flag. Ray-Traced / Full Path
    /// Tracing are labelled unsupported in this build (no RT
    /// pipeline exists yet) and must be shown disabled.
    pub fn quality_options(&self) -> Vec<QualityOption> {
        quality_options(self.features)
    }

    /// True when the generic frame-interpolation compute pass
    /// can run on this device. It is always true for a wgpu
    /// device (the pass is a plain compute shader, not an SDK);
    /// it says nothing about FSR/DLSS, which remain unsupported.
    pub fn generic_interpolation_supported(&self) -> bool {
        true
    }

    /// Generic frame interpolation on the GPU (NOT FSR): blend
    /// the previous and current RGBA8 frames with factor `alpha`
    /// (0 = previous, 1 = current) through the compute shader in
    /// [`frame_gen::INTERP_SHADER`] and return the blended
    /// RGBA8 frame. Motion-agnostic blending — no optical flow.
    /// Both frames must be `width * height * 4` bytes.
    pub fn interpolate_frames_gpu(
        &self,
        prev: &[u8],
        curr: &[u8],
        width: u32,
        height: u32,
        alpha: f32,
    ) -> Result<Vec<u8>> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .context("interpolation frame dimensions overflow addressable memory")?;
        if prev.len() != expected || curr.len() != expected {
            bail!("interpolation frames must each be {expected} bytes for {width}x{height} RGBA8");
        }
        if width == 0 || height == 0 {
            bail!("interpolation frame dimensions must be > 0");
        }
        let (pipeline, layout) = {
            let mut cache = self
                .interp_pipeline
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(cached) = &*cache {
                (cached.0.clone(), cached.1.clone())
            } else {
                let layout =
                    self.device
                        .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                            label: Some("interp-bind-group-layout"),
                            entries: &[
                                wgpu::BindGroupLayoutEntry {
                                    binding: 0,
                                    visibility: wgpu::ShaderStages::COMPUTE,
                                    ty: wgpu::BindingType::Texture {
                                        sample_type: wgpu::TextureSampleType::Float {
                                            filterable: false,
                                        },
                                        view_dimension: wgpu::TextureViewDimension::D2,
                                        multisampled: false,
                                    },
                                    count: None,
                                },
                                wgpu::BindGroupLayoutEntry {
                                    binding: 1,
                                    visibility: wgpu::ShaderStages::COMPUTE,
                                    ty: wgpu::BindingType::Texture {
                                        sample_type: wgpu::TextureSampleType::Float {
                                            filterable: false,
                                        },
                                        view_dimension: wgpu::TextureViewDimension::D2,
                                        multisampled: false,
                                    },
                                    count: None,
                                },
                                wgpu::BindGroupLayoutEntry {
                                    binding: 2,
                                    visibility: wgpu::ShaderStages::COMPUTE,
                                    ty: wgpu::BindingType::StorageTexture {
                                        access: wgpu::StorageTextureAccess::WriteOnly,
                                        format: wgpu::TextureFormat::Rgba8Unorm,
                                        view_dimension: wgpu::TextureViewDimension::D2,
                                    },
                                    count: None,
                                },
                                wgpu::BindGroupLayoutEntry {
                                    binding: 3,
                                    visibility: wgpu::ShaderStages::COMPUTE,
                                    ty: wgpu::BindingType::Buffer {
                                        ty: wgpu::BufferBindingType::Uniform,
                                        has_dynamic_offset: false,
                                        min_binding_size: None,
                                    },
                                    count: None,
                                },
                            ],
                        });
                let shader = self
                    .device
                    .create_shader_module(wgpu::ShaderModuleDescriptor {
                        label: Some("generic-interp-shader"),
                        source: wgpu::ShaderSource::Wgsl(frame_gen::INTERP_SHADER.into()),
                    });
                let pipeline_layout =
                    self.device
                        .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                            label: Some("interp-pipeline-layout"),
                            bind_group_layouts: &[Some(&layout)],
                            immediate_size: 0,
                        });
                let pipeline =
                    self.device
                        .create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                            label: Some("generic-interp-pipeline"),
                            layout: Some(&pipeline_layout),
                            module: &shader,
                            entry_point: Some("main"),
                            compilation_options: Default::default(),
                            cache: None,
                        });
                let pair = (pipeline.clone(), layout.clone());
                *cache = Some(pair);
                (pipeline, layout)
            }
        };
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        // `write_texture` and `copy_texture_to_buffer` require
        // bytes_per_row to be a multiple of 256
        // (`COPY_BYTES_PER_ROW_ALIGNMENT`); a tight row of
        // `width * 4` bytes is only valid when the width happens
        // to be a multiple of 64 texels, so rows are padded to
        // 256 bytes on upload and stripped again on readback.
        let bytes_per_row_unpadded = width
            .checked_mul(4)
            .context("interpolation frame width overflows")?;
        let padded_bytes_per_row = bytes_per_row_unpadded.div_ceil(256) * 256;
        let padded_len = padded_bytes_per_row as usize * height as usize;
        let pad_rows = |data: &[u8]| -> Vec<u8> {
            let mut padded = vec![0u8; padded_len];
            for y in 0..height as usize {
                let src = y * bytes_per_row_unpadded as usize;
                let dst = y * padded_bytes_per_row as usize;
                padded[dst..dst + bytes_per_row_unpadded as usize]
                    .copy_from_slice(&data[src..src + bytes_per_row_unpadded as usize]);
            }
            padded
        };
        let upload = |label: &str, data: &[u8]| -> wgpu::Texture {
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let padded = pad_rows(data);
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &padded,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bytes_per_row),
                    rows_per_image: Some(height),
                },
                size,
            );
            texture
        };
        let prev_tex = upload("interp-prev", prev);
        let curr_tex = upload("interp-curr", curr);
        let out_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("interp-output"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let params = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("interp-params"),
                contents: bytemuck::cast_slice(&[alpha.clamp(0.0, 1.0), 0.0, 0.0, 0.0]),
                usage: wgpu::BufferUsages::UNIFORM,
            });
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("interp-bind-group"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(
                        &prev_tex.create_view(&wgpu::TextureViewDescriptor::default()),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(
                        &curr_tex.create_view(&wgpu::TextureViewDescriptor::default()),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(
                        &out_tex.create_view(&wgpu::TextureViewDescriptor::default()),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: params.as_entire_binding(),
                },
            ],
        });
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("interp-readback"),
            size: padded_len as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("interp-encoder"),
            });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("generic-interp-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.dispatch_workgroups(width.div_ceil(8), height.div_ceil(8), 1);
        }
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &out_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bytes_per_row),
                    rows_per_image: Some(height),
                },
            },
            size,
        );
        self.queue.submit([encoder.finish()]);
        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .context("wgpu device poll failed during interpolation readback")?;
        rx.recv()
            .context("interpolation readback callback never fired")?
            .context("failed to map interpolation readback buffer")?;
        let mapped = slice.get_mapped_range()?;
        // Strip the 256-byte row padding: callers get the tight
        // `width * 4` bytes per row they passed in.
        let mut data = Vec::with_capacity(expected);
        for y in 0..height as usize {
            let start = y * padded_bytes_per_row as usize;
            data.extend_from_slice(&mapped[start..start + bytes_per_row_unpadded as usize]);
        }
        drop(mapped);
        readback.unmap();
        Ok(data)
    }

    /// Run the REAL AMD FSR 3 optical-flow prepare-luma pass
    /// (`ffx_opticalflow_prepare_luma_pass`, FidelityFX SDK 2.4.0,
    /// MIT, vendored in `vendor/fidelityfx/spv/`) over one RGBA8
    /// frame and return one luma value per pixel, row-major.
    ///
    /// This is the entry point of FSR 3 optical flow: each thread
    /// reads a 2x2 block of the current colour frame, computes
    /// Rec.709 luma (`0.2126R + 0.7152G + 0.0722B`, linear LDR
    /// transfer function 0), and stores `trunc(luma * 255)` as a
    /// `uint` into a full-resolution `R32Uint` texture. It was
    /// the first FSR 3 pass wired end to end, because it was the
    /// only one whose inputs the renderer already had: the
    /// current colour frame. The full chain is NOT wired yet —
    /// the `FsrPipeline` module is not built (see
    /// [`frame_gen::FSR3_MISSING_INPUTS`]) — but every chain
    /// pass now loads on a feature-enabled device, so this
    /// method remains as the single-pass entry point and as the
    /// chain's first dispatch. It does NOT generate frames on
    /// its own — it is one stage of the optical-flow chain.
    ///
    /// The pass is honestly gated by its inputs, not by a flag:
    /// it runs whenever it is called (the shader is real and the
    /// inputs are real), but calling it does not enable FSR frame
    /// generation — `fsr_supported` stays `false` because the rest
    /// of the pipeline (motion vectors, depth, exposure, the other
    /// 12 frame-interpolation passes, swapchain pacing) is missing;
    /// see [`frame_gen::FSR3_MISSING_INPUTS`].
    pub fn fsr_optical_flow_prepare_luma(
        &self,
        curr: &[u8],
        width: u32,
        height: u32,
    ) -> Result<Vec<u32>> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .context("prepare-luma frame dimensions overflow addressable memory")?;
        if curr.len() != expected {
            bail!("prepare-luma frame must be {expected} bytes for {width}x{height} RGBA8");
        }
        if width == 0 || height == 0 {
            bail!("prepare-luma frame dimensions must be > 0");
        }
        let (pipeline, layout) = {
            let mut cache = self
                .fsr_prepare_luma_pipeline
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(cached) = &*cache {
                (cached.0.clone(), cached.1.clone())
            } else {
                // Bindings come from the compiled SPIR-V (DXC with
                // -fvk-b-shift 0 / -fvk-t-shift 100 / -fvk-u-shift 200):
                // cbOF = 0, r_input_color = 100, rw_optical_flow_input = 200.
                let layout =
                    self.device
                        .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                            label: Some("fsr-prepare-luma-bind-group-layout"),
                            entries: &[
                                wgpu::BindGroupLayoutEntry {
                                    binding: frame_gen::FSR3_PREPARE_LUMA_BIND_CB,
                                    visibility: wgpu::ShaderStages::COMPUTE,
                                    ty: wgpu::BindingType::Buffer {
                                        ty: wgpu::BufferBindingType::Uniform,
                                        has_dynamic_offset: false,
                                        min_binding_size: None,
                                    },
                                    count: None,
                                },
                                wgpu::BindGroupLayoutEntry {
                                    binding: frame_gen::FSR3_PREPARE_LUMA_BIND_SRV_COLOR,
                                    visibility: wgpu::ShaderStages::COMPUTE,
                                    ty: wgpu::BindingType::Texture {
                                        sample_type: wgpu::TextureSampleType::Float {
                                            filterable: false,
                                        },
                                        view_dimension: wgpu::TextureViewDimension::D2,
                                        multisampled: false,
                                    },
                                    count: None,
                                },
                                wgpu::BindGroupLayoutEntry {
                                    binding: frame_gen::FSR3_PREPARE_LUMA_BIND_UAV_LUMA,
                                    visibility: wgpu::ShaderStages::COMPUTE,
                                    ty: wgpu::BindingType::StorageTexture {
                                        access: wgpu::StorageTextureAccess::ReadWrite,
                                        format: wgpu::TextureFormat::R32Uint,
                                        view_dimension: wgpu::TextureViewDimension::D2,
                                    },
                                    count: None,
                                },
                            ],
                        });
                let shader = frame_gen::fsr3_shader_module(
                    &self.device,
                    frame_gen::FSR3_PREPARE_LUMA_PASS,
                )
                .context("vendored FSR 3 prepare-luma SPIR-V pass is missing")?;
                let pipeline_layout =
                    self.device
                        .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                            label: Some("fsr-prepare-luma-pipeline-layout"),
                            bind_group_layouts: &[Some(&layout)],
                            immediate_size: 0,
                        });
                let pipeline =
                    self.device
                        .create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                            label: Some("fsr-prepare-luma-pipeline"),
                            layout: Some(&pipeline_layout),
                            module: &shader,
                            entry_point: Some("CS"),
                            compilation_options: Default::default(),
                            cache: None,
                        });
                let pair = (pipeline.clone(), layout.clone());
                *cache = Some(pair);
                (pipeline, layout)
            }
        };
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        // Same 256-byte row-padding rule as `interpolate_frames_gpu`.
        let bytes_per_row_unpadded = width
            .checked_mul(4)
            .context("prepare-luma frame width overflows")?;
        let padded_bytes_per_row = bytes_per_row_unpadded.div_ceil(256) * 256;
        let padded_len = padded_bytes_per_row as usize * height as usize;
        let pad_rows = |data: &[u8]| -> Vec<u8> {
            let mut padded = vec![0u8; padded_len];
            for y in 0..height as usize {
                let src = y * bytes_per_row_unpadded as usize;
                let dst = y * padded_bytes_per_row as usize;
                padded[dst..dst + bytes_per_row_unpadded as usize]
                    .copy_from_slice(&data[src..src + bytes_per_row_unpadded as usize]);
            }
            padded
        };
        let curr_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("fsr-prepare-luma-input"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &curr_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &pad_rows(curr),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded_bytes_per_row),
                rows_per_image: Some(height),
            },
            size,
        );
        let out_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("fsr-prepare-luma-output"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R32Uint,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let cb = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("fsr-prepare-luma-cbOF"),
                contents: &frame_gen::fsr3_prepare_luma_cb(width, height, 0),
                usage: wgpu::BufferUsages::UNIFORM,
            });
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("fsr-prepare-luma-bind-group"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: frame_gen::FSR3_PREPARE_LUMA_BIND_CB,
                    resource: cb.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: frame_gen::FSR3_PREPARE_LUMA_BIND_SRV_COLOR,
                    resource: wgpu::BindingResource::TextureView(
                        &curr_tex.create_view(&wgpu::TextureViewDescriptor::default()),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: frame_gen::FSR3_PREPARE_LUMA_BIND_UAV_LUMA,
                    resource: wgpu::BindingResource::TextureView(
                        &out_tex.create_view(&wgpu::TextureViewDescriptor::default()),
                    ),
                },
            ],
        });
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fsr-prepare-luma-readback"),
            size: padded_len as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("fsr-prepare-luma-encoder"),
            });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("fsr-prepare-luma-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            // 16x16 threads, each covering a 2x2 block: 32 pixels
            // per workgroup dimension.
            let span = frame_gen::FSR3_PREPARE_LUMA_THREAD_GROUP
                * frame_gen::FSR3_PREPARE_LUMA_PIXELS_PER_THREAD;
            pass.dispatch_workgroups(width.div_ceil(span), height.div_ceil(span), 1);
        }
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &out_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bytes_per_row),
                    rows_per_image: Some(height),
                },
            },
            size,
        );
        self.queue.submit([encoder.finish()]);
        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .context("wgpu device poll failed during prepare-luma readback")?;
        rx.recv()
            .context("prepare-luma readback callback never fired")?
            .context("failed to map prepare-luma readback buffer")?;
        let mapped = slice.get_mapped_range()?;
        let mut data = Vec::with_capacity((width as usize) * (height as usize));
        for y in 0..height as usize {
            let start = y * padded_bytes_per_row as usize;
            let row = &mapped[start..start + bytes_per_row_unpadded as usize];
            data.extend(row.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])));
        }
        drop(mapped);
        readback.unmap();
        Ok(data)
    }

    /// Grounded GPU memory figures for `scene`, read from this
    /// renderer's real caches (see [`SceneGpuStats`]). The
    /// profiler turns these into its grounded VRAM estimate;
    /// this method is the renderer's side of that seam. Reading
    /// a sprite PNG from disk happens here (a cache miss uploads
    /// it, exactly as a frame render would).
    pub fn gpu_stats_for_scene(&self, scene: &Scene) -> Result<SceneGpuStats> {
        let mut stats = SceneGpuStats::default();
        let mut seen_meshes: HashMap<String, Arc<GpuMesh>> = HashMap::new();
        let mut seen_sprites: HashMap<String, ()> = HashMap::new();
        for obj in &scene.objects {
            if !obj.visible {
                continue;
            }
            match obj.kind {
                ObjectKind::Model3d => {
                    if let Some(asset) = obj.asset.as_deref() {
                        let mesh = match seen_meshes.get(asset) {
                            Some(mesh) => Some(Arc::clone(mesh)),
                            None => {
                                let mesh = self.gpu_mesh_for_asset(asset)?;
                                if let Some(mesh) = &mesh {
                                    seen_meshes.insert(asset.to_string(), Arc::clone(mesh));
                                }
                                mesh
                            }
                        };
                        if let Some(mesh) = mesh {
                            stats.mesh_vertex_bytes = stats
                                .mesh_vertex_bytes
                                .saturating_add(mesh.vertex_count.saturating_mul(32));
                            stats.mesh_index_bytes = stats
                                .mesh_index_bytes
                                .saturating_add(mesh.index_count.saturating_mul(4));
                            stats.mesh_texture_bytes =
                                stats.mesh_texture_bytes.saturating_add(mesh.texture_bytes);
                        } else {
                            stats.uncached_model_objects += 1;
                        }
                    } else {
                        stats.uncached_model_objects += 1;
                    }
                }
                ObjectKind::Box3d => {
                    // Fallback cube: 36 vertices, 0 indices
                    // (non-indexed). Its real cost is counted here,
                    // so it is NOT an uncached-model object.
                    stats.mesh_vertex_bytes = stats.mesh_vertex_bytes.saturating_add(36 * 32);
                }
                ObjectKind::Sprite2d => {
                    if let Some(asset) = obj.asset.as_deref() {
                        if seen_sprites.insert(asset.to_string(), ()).is_some() {
                            // Already counted for this scene.
                        } else if let Some(texture) = self.sprite_texture_for_asset(asset)? {
                            stats.sprite_texture_bytes =
                                stats.sprite_texture_bytes.saturating_add(texture.byte_len);
                            stats.sprite_texture_count += 1;
                        } else {
                            stats.untextured_sprite_objects += 1;
                        }
                    } else {
                        stats.untextured_sprite_objects += 1;
                    }
                }
                _ => {}
            }
        }
        if shadow_caster(scene).is_some() {
            stats.shadow_map_bytes = stats
                .shadow_map_bytes
                .saturating_add((SHADOW_MAP_SIZE as u64) * (SHADOW_MAP_SIZE as u64) * 4);
        }
        if omni_shadow_caster(scene).is_some() {
            stats.shadow_map_bytes = stats.shadow_map_bytes.saturating_add(
                6 * (OMNI_SHADOW_MAP_SIZE as u64) * (OMNI_SHADOW_MAP_SIZE as u64) * 4,
            );
        }
        Ok(stats)
    }

    /// Sprite texture cache contents: `(asset path, width, height,
    /// bytes)` per cached texture, for diagnostics and tests.
    pub fn sprite_texture_stats(&self) -> Vec<(String, u32, u32, u64)> {
        let cache = self
            .sprite_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut out: Vec<(String, u32, u32, u64)> = cache
            .iter()
            .map(|(asset, cached)| {
                (
                    asset.clone(),
                    cached.texture.width,
                    cached.texture.height,
                    cached.texture.byte_len,
                )
            })
            .collect();
        out.sort();
        out
    }

    /// Load (or fetch from cache) the GPU texture for a sprite
    /// asset path. Returns `Ok(None)` — never an error — when the
    /// asset is missing, not a `.png`, or undecodable, so a broken
    /// sprite asset falls back to the hash colour instead of
    /// failing the frame. Only PNG is supported in this phase
    /// (other formats fall back the same way). The cache is
    /// keyed by path + content fingerprint, so editing the PNG
    /// outside the engine re-uploads it on the next frame.
    fn sprite_texture_for_asset(&self, asset: &str) -> Result<Option<Arc<GpuTexture>>> {
        let is_png = Path::new(asset)
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("png"));
        if !is_png {
            return Ok(None);
        }
        let contents = match std::fs::read(asset) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("reading sprite asset {asset:?}"));
            }
        };
        let fingerprint = AssetFingerprint::from_contents(&contents, None, &[]);
        {
            let cache = self
                .sprite_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(cached) = cache.get(asset) {
                if cached.fingerprint == fingerprint {
                    return Ok(Some(Arc::clone(&cached.texture)));
                }
            }
        }
        let (width, height, rgba8) = match decode_png_rgba8(&contents) {
            Ok(decoded) => decoded,
            Err(_) => return Ok(None),
        };
        let texture = match create_gpu_texture(
            &self.device,
            &self.queue,
            &self.texture_bind_group_layout,
            width,
            height,
            &rgba8,
            ImportedSampler::default(),
        ) {
            Ok(texture) => Arc::new(texture),
            Err(_) => return Ok(None),
        };
        let mut cache = self
            .sprite_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.insert(
            asset.to_string(),
            CachedSpriteTexture {
                fingerprint,
                texture: Arc::clone(&texture),
            },
        );
        Ok(Some(texture))
    }

    fn gpu_mesh_for_asset(&self, asset: &str) -> Result<Option<Arc<GpuMesh>>> {
        let path = Path::new(asset);
        let metadata = match std::fs::metadata(path) {
            Ok(metadata) if metadata.is_file() => metadata,
            Ok(_) => return Ok(None),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("reading model asset {asset:?}"));
            }
        };
        let contents = match std::fs::read(path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("reading model asset {asset:?}"));
            }
        };
        let external_sidecar_contents = if path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("gltf"))
        {
            let mut sidecar_paths = importers::external_gltf_buffer_paths(path, &contents)
                .with_context(|| format!("reading external buffer paths for {asset:?}"))?;
            sidecar_paths.extend(
                importers::external_gltf_image_paths(path, &contents)
                    .with_context(|| format!("reading external image paths for {asset:?}"))?,
            );
            sidecar_paths
                .into_iter()
                .map(|buffer_path| {
                    std::fs::read(&buffer_path)
                        .with_context(|| format!("reading glTF sidecar {}", buffer_path.display()))
                })
                .collect::<Result<Vec<_>>>()?
        } else {
            Vec::new()
        };
        let fingerprint = AssetFingerprint::from_contents(
            &contents,
            metadata.modified().ok(),
            &external_sidecar_contents,
        );
        {
            let cache = self
                .mesh_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(cached) = cache.get(asset) {
                if cached.fingerprint == fingerprint {
                    let mesh = Arc::clone(&cached.mesh);
                    return Ok((!mesh.primitives.is_empty()).then_some(mesh));
                }
            }
        }

        let imported = match importers::import_file(path) {
            Ok(imported) => imported,
            Err(importers::ImportError::Unsupported(_)) => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("importing model asset {asset:?}"));
            }
        };
        let mesh = Arc::new(self.upload_imported_model(&imported)?);
        let mut cache = self
            .mesh_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.insert(
            asset.to_string(),
            CachedGpuMesh {
                fingerprint,
                mesh: Arc::clone(&mesh),
            },
        );
        Ok((!mesh.primitives.is_empty()).then_some(mesh))
    }

    fn upload_imported_model(&self, model: &ImportedModel) -> Result<GpuMesh> {
        let mut primitives = Vec::new();
        let mut total_vertex_count: u64 = 0;
        let mut total_index_count: u64 = 0;
        let local_bounds = imported_model_local_bounds(model);
        let textures = model
            .textures
            .iter()
            .map(|texture| {
                let image = model.images.get(texture.image_index).with_context(|| {
                    format!("texture references missing image {}", texture.image_index)
                })?;
                create_gpu_texture(
                    &self.device,
                    &self.queue,
                    &self.texture_bind_group_layout,
                    image.width,
                    image.height,
                    &image.rgba8,
                    texture.sampler,
                )
            })
            .collect::<Result<Vec<_>>>()?;
        let max_buffer_size = self.device.limits().max_buffer_size;
        for (primitive_index, primitive) in model.primitives.iter().enumerate() {
            if primitive.indices.is_empty() {
                continue;
            }
            let vertices = imported_vertices(
                &primitive.positions,
                &primitive.indices,
                &primitive.normals,
                &primitive.tex_coords,
                &primitive.metallic_roughness_tex_coords,
                &primitive.normal_tex_coords,
            )
            .with_context(|| format!("building imported primitive {primitive_index}"))?;
            let vertex_bytes = std::mem::size_of_val(vertices.as_slice()) as u64;
            let index_bytes = std::mem::size_of_val(primitive.indices.as_slice()) as u64;
            if vertex_bytes > max_buffer_size || index_bytes > max_buffer_size {
                bail!(
                    "imported primitive {primitive_index} exceeds the device's maximum buffer size"
                );
            }
            let index_count = u32::try_from(primitive.indices.len())
                .context("imported primitive has more than u32::MAX indices")?;
            total_vertex_count = total_vertex_count.saturating_add(vertices.len() as u64);
            total_index_count = total_index_count.saturating_add(primitive.indices.len() as u64);
            let vertex_buffer = self
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("imported-mesh-vertices"),
                    contents: bytemuck::cast_slice(&vertices),
                    usage: wgpu::BufferUsages::VERTEX,
                });
            let index_buffer = self
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("imported-mesh-indices"),
                    contents: bytemuck::cast_slice(&primitive.indices),
                    usage: wgpu::BufferUsages::INDEX,
                });
            let base_color_texture = primitive
                .base_color_texture
                .and_then(|index| textures.get(index))
                .unwrap_or(&self.white_texture);
            let metallic_roughness_texture = primitive
                .metallic_roughness_texture
                .and_then(|index| textures.get(index))
                .unwrap_or(&self.white_texture);
            let normal_texture_index = primitive
                .normal_texture
                .filter(|index| *index < textures.len());
            let normal_texture = normal_texture_index
                .and_then(|index| textures.get(index))
                .unwrap_or(&self.white_texture);
            let use_normal_map = normal_texture_index.is_some()
                && primitive.normal_tex_coords.len() == primitive.positions.len();
            let normal_scale = if primitive.normal_scale.is_finite() {
                primitive.normal_scale
            } else {
                1.0
            };
            let texture_bind_group = create_material_texture_bind_group(
                &self.device,
                &self.texture_bind_group_layout,
                base_color_texture,
                metallic_roughness_texture,
                normal_texture,
            );
            primitives.push(GpuMeshPrimitive {
                vertex_buffer,
                index_buffer,
                index_count,
                pbr_factors: primitive.pbr_factors,
                texture_bind_group,
                alpha_mode: primitive.alpha_mode,
                alpha_cutoff: primitive.alpha_cutoff,
                normal_scale,
                use_normal_map,
            });
        }
        let texture_bytes = textures.iter().map(|t| t.byte_len).sum();
        Ok(GpuMesh {
            primitives,
            _textures: textures,
            local_bounds,
            vertex_count: total_vertex_count,
            index_count: total_index_count,
            texture_bytes,
        })
    }

    fn upload_deformed_surface(&self, surface: &DeformedSurfaceMesh) -> Result<GpuDeformedSurface> {
        if surface.positions.len() < 3
            || surface.normals.len() != surface.positions.len()
            || surface.node_indices.len() != surface.positions.len()
        {
            bail!("deformed FEM surface positions, normals, and node mapping must have matching lengths of at least three");
        }
        if surface.indices.is_empty() || !surface.indices.len().is_multiple_of(3) {
            bail!("deformed FEM surface indices must be a non-empty triangle list");
        }
        let index_count = u32::try_from(surface.indices.len())
            .context("deformed FEM surface has more than u32::MAX indices")?;
        let mut vertices = Vec::with_capacity(surface.positions.len());
        for (&position, &normal) in surface.positions.iter().zip(&surface.normals) {
            if position.iter().any(|component| !component.is_finite())
                || normal.iter().any(|component| !component.is_finite())
            {
                bail!("deformed FEM surface contains a non-finite position or normal");
            }
            let magnitude =
                (normal[0] * normal[0] + normal[1] * normal[1] + normal[2] * normal[2]).sqrt();
            if !magnitude.is_finite() || magnitude <= 1.0e-10 {
                bail!("deformed FEM surface contains an undefined vertex normal");
            }
            vertices.push(Vertex {
                position,
                normal: [
                    normal[0] / magnitude,
                    normal[1] / magnitude,
                    normal[2] / magnitude,
                ],
                shade: 1.0,
                material_tex_coords: [0.0; 4],
                normal_tex_coords: [0.0; 2],
                tangent: [1.0, 0.0, 0.0, 1.0],
            });
        }
        if surface
            .indices
            .iter()
            .any(|&index| index as usize >= surface.positions.len())
        {
            bail!("deformed FEM surface index is out of bounds");
        }
        let max_buffer_size = self.device.limits().max_buffer_size;
        let vertex_bytes = std::mem::size_of_val(vertices.as_slice()) as u64;
        let index_bytes = std::mem::size_of_val(surface.indices.as_slice()) as u64;
        if vertex_bytes > max_buffer_size || index_bytes > max_buffer_size {
            bail!("deformed FEM surface exceeds the device's maximum buffer size");
        }
        let vertex_buffer = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("deformed-fem-surface-vertices"),
                contents: bytemuck::cast_slice(&vertices),
                usage: wgpu::BufferUsages::VERTEX,
            });
        let index_buffer = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("deformed-fem-surface-indices"),
                contents: bytemuck::cast_slice(&surface.indices),
                usage: wgpu::BufferUsages::INDEX,
            });
        Ok(GpuDeformedSurface {
            vertex_buffer,
            index_buffer,
            index_count,
        })
    }

    fn validate_video_frame(&self, frame: &VideoFrame) -> Result<()> {
        let expected_len = (frame.width as usize)
            .checked_mul(frame.height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .context("video frame dimensions overflow addressable memory")?;
        if frame.width == 0 || frame.height == 0 || frame.rgba.len() != expected_len {
            bail!("video frame must have non-zero dimensions and tightly packed RGBA8 pixels");
        }
        if frame.width > self.device.limits().max_texture_dimension_2d
            || frame.height > self.device.limits().max_texture_dimension_2d
        {
            bail!("video frame dimensions exceed the GPU texture limit");
        }
        if expected_len > 256 * 1024 * 1024 {
            bail!("video frame exceeds the 256 MiB upload limit");
        }
        if !frame.timestamp_secs.is_finite() {
            bail!("video frame timestamp must be finite");
        }
        Ok(())
    }

    fn encode_video_frame(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        frame: &VideoFrame,
    ) -> Result<()> {
        self.validate_video_frame(frame)?;
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("decoded-video-frame"),
            size: wgpu::Extent3d {
                width: frame.width,
                height: frame.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &frame.rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(
                    frame
                        .width
                        .checked_mul(4)
                        .context("video frame row byte count overflow")?,
                ),
                rows_per_image: Some(frame.height),
            },
            wgpu::Extent3d {
                width: frame.width,
                height: frame.height,
                depth_or_array_layers: 1,
            },
        );
        let texture_view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let sampler = self.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("decoded-video-frame-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let mut cache = self
            .video_pipelines
            .lock()
            .map_err(|_| anyhow::anyhow!("video pipeline cache poisoned"))?;
        let pipelines = cache
            .entry(target_format)
            .or_insert_with(|| make_video_pipelines(&self.device, target_format));
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("decoded-video-frame-bind-group"),
            layout: &pipelines.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&texture_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("decoded-video-frame-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target_view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            depth_stencil_attachment: None,
            occlusion_query_set: None,
            timestamp_writes: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&pipelines.pipeline);
        pass.set_bind_group(0, &bind_group, &[]);
        pass.draw(0..3, 0..1);
        Ok(())
    }

    /// Render `scene` to an offscreen `width` x `height` image and
    /// return raw RGBA8 pixels (row-major, top row first, 4 bytes/px).
    ///
    /// Uses `scene.active_camera_id` when set, otherwise the legacy default
    /// view. Invalid sizes or selected cameras return an error.
    pub fn render_to_image(&self, scene: &Scene, width: u32, height: u32) -> Result<Vec<u8>> {
        self.render_to_image_with_overlay(scene, width, height, &[])
    }

    /// Render `scene` to an offscreen image using an explicit perspective
    /// camera, overriding `scene.active_camera_id` for this call.
    pub fn render_to_image_with_camera(
        &self,
        scene: &Scene,
        width: u32,
        height: u32,
        camera: &RenderCamera,
    ) -> Result<Vec<u8>> {
        let camera = SceneRenderCamera::from(*camera);
        self.render_to_image_internal(scene, width, height, &[], &[], &[], None, None, &camera)
    }

    /// Record the shadow + scene + overlay passes for one frame
    /// into `encoder`. The scene (no HUD) renders into
    /// `scene_texture`; when `split_hud` is true the scene is
    /// then blitted onto `present_texture` and the UI overlay
    /// pass draws on top of that — so `scene_texture` stays
    /// HUD-less for the frame-gen inputs. When `split_hud` is
    /// false (the stereo path) the scene renders straight into
    /// `present_texture` and `scene_texture` is ignored (pass the
    /// same texture for both). The scene pass also writes the
    /// motion-vector target (`velocity_view`, always supplied)
    /// and keeps the depth attachment (`Store`, for the
    /// depth-extract pass). `frame` carries the jittered
    /// view-projection and the previous frame's history for the
    /// velocity computation. Returns the draw-call count plus
    /// every drawn object's model matrix (by object id), for the
    /// next frame's history.
    ///
    /// Shared by the headless readback path
    /// ([`Renderer::render_to_image_with_overlay`]) and the
    /// surface-present path ([`Renderer::render_presented`]). Both use
    /// this encoder; surface presentation and existing image APIs use the
    /// default camera, while the explicit offscreen method may supply another.
    #[allow(clippy::too_many_arguments)]
    fn encode_scene_frame(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        scene_texture: &wgpu::Texture,
        present_texture: &wgpu::Texture,
        present_format: wgpu::TextureFormat,
        split_hud: bool,
        depth_view: &wgpu::TextureView,
        velocity_view: &wgpu::TextureView,
        scene: &Scene,
        frame: &FrameGenFrame,
        camera_position: [f32; 3],
        overlay: &[UiRect],
        vector_paths: &[UiPath],
        vector_strokes: &[UiStrokePath],
        vector_paths_under_rects: bool,
        deformed_surface: Option<(&DeformedSurfaceMesh, &GameObject)>,
        width: u32,
        height: u32,
        pipelines: &ColorPipelines,
    ) -> Result<EncodedSceneFrame> {
        let mut draw_calls = 0;
        let mut models: Vec<(String, Mat4)> = Vec::new();
        let view_proj = frame.view_proj;
        let deformed_surface_draw = match deformed_surface {
            Some((surface, object)) if object.visible => {
                let transform_values = [
                    object.position.x,
                    object.position.y,
                    object.position.z,
                    object.rotation.x,
                    object.rotation.y,
                    object.rotation.z,
                    object.scale.x,
                    object.scale.y,
                    object.scale.z,
                    object.material.base_colour[0],
                    object.material.base_colour[1],
                    object.material.base_colour[2],
                    object.material.metallic,
                    object.material.roughness,
                    object.material.emissive_strength,
                ];
                if transform_values.iter().any(|value| !value.is_finite()) {
                    bail!("deformed FEM surface object has non-finite transform or material data");
                }
                if object.scale.x == 0.0 || object.scale.y == 0.0 || object.scale.z == 0.0 {
                    bail!("deformed FEM surface object scale must be non-zero on every axis");
                }
                let gpu_surface = self.upload_deformed_surface(surface)?;
                let model = Mat4::trs(
                    object.position.x,
                    object.position.y,
                    object.position.z,
                    object.rotation.x,
                    object.rotation.y,
                    object.rotation.z,
                    object.scale.x,
                    object.scale.y,
                    object.scale.z,
                );
                models.push((object.id.clone(), model));
                let instance = Instance {
                    model: model.0,
                    normal: model.normal_matrix(),
                    colour: [
                        object.material.base_colour[0],
                        object.material.base_colour[1],
                        object.material.base_colour[2],
                        1.0,
                    ],
                    material: [
                        object.material.metallic,
                        object.material.roughness,
                        object.material.emissive_strength,
                        material_code(object.material.kind),
                    ],
                    render_params: [0.0; 4],
                    prev_model: prev_model_for(&frame.prev_models, &object.id, model),
                };
                let instance_buffer =
                    self.device
                        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("deformed-fem-surface-instance"),
                            contents: bytemuck::cast_slice(&[instance]),
                            usage: wgpu::BufferUsages::VERTEX,
                        });
                Some((gpu_surface, instance_buffer))
            }
            _ => None,
        };
        // Automatic lighting: scene lights (or one default light if
        // the scene has none) + view-projection in one uniform block.
        let lights = collect_lights(scene);
        let uniforms = LightingUniforms::new(view_proj, camera_position, &lights);
        let uniform_buffer = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("lighting-uniform"),
                contents: bytemuck::cast_slice(&[uniforms]),
                usage: wgpu::BufferUsages::UNIFORM,
            });
        // Frame-gen uniforms: previous frame's (jittered)
        // view-projection + resolution + exposure + jitter, for
        // the velocity computation (binding 6 of the scene layout).
        let frame_gen_uniforms = FrameGenUniforms {
            prev_view_proj: frame.prev_view_proj.0,
            resolution: [width as f32, height as f32],
            exposure: frame.exposure,
            _pad0: 0.0,
            jitter: frame.jitter,
            _pad1: [0.0; 2],
        };
        let frame_gen_uniform_buffer =
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("frame-gen-uniform"),
                    contents: bytemuck::cast_slice(&[frame_gen_uniforms]),
                    usage: wgpu::BufferUsages::UNIFORM,
                });

        // Tier-1 shadow maps: a directional light with `shadows`
        // on gets a 1024x1024 depth texture, its frustum fitted to
        // the scene bounds; the first point/spot light with
        // `shadows` on gets a 6-face cube depth texture. When
        // there is no caster of a kind, a dummy texture is bound
        // and the map is marked inactive.
        let shadow_sampler = self.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("shadow-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });
        let bounds = if shadow_caster(scene).is_some() {
            let mut model_bounds = HashMap::new();
            let mut seen_assets = HashSet::new();
            for object in scene
                .objects
                .iter()
                .filter(|object| object.visible && object.kind == ObjectKind::Model3d)
            {
                let Some(asset) = object.asset.as_deref() else {
                    continue;
                };
                if !seen_assets.insert(asset) {
                    continue;
                }
                if let Some(bounds) = self
                    .gpu_mesh_for_asset(asset)?
                    .and_then(|mesh| mesh.local_bounds)
                {
                    model_bounds.insert(asset.to_string(), bounds);
                }
            }
            scene_bounds_with_model_bounds(scene, &model_bounds)
        } else {
            scene_bounds(scene)
        };
        let omni_caster = omni_shadow_caster(scene);
        let (shadow_view, shadow_uniforms, shadow_caster_light) = match shadow_caster(scene) {
            Some(caster) => {
                let shadow_tex = self.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("shadow-map"),
                    size: wgpu::Extent3d {
                        width: SHADOW_MAP_SIZE,
                        height: SHADOW_MAP_SIZE,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Depth32Float,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                });
                let vp = light_space_matrix_for_bounds(&caster, &bounds);
                let uniforms = match &omni_caster {
                    Some(omni) => {
                        ShadowUniforms::with_omni(vp, true, omni.light.position, omni.far)
                    }
                    None => ShadowUniforms::active(vp),
                };
                (
                    shadow_tex.create_view(&wgpu::TextureViewDescriptor::default()),
                    uniforms,
                    Some(caster),
                )
            }
            None => {
                let dummy = self.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("shadow-dummy"),
                    size: wgpu::Extent3d {
                        width: 1,
                        height: 1,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Depth32Float,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                });
                let uniforms = match &omni_caster {
                    Some(omni) => ShadowUniforms::with_omni(
                        Mat4::identity(),
                        false,
                        omni.light.position,
                        omni.far,
                    ),
                    None => ShadowUniforms::inactive(),
                };
                (
                    dummy.create_view(&wgpu::TextureViewDescriptor::default()),
                    uniforms,
                    None,
                )
            }
        };
        // Omni (point/spot cube) shadow texture: 6 layers, one
        // per cube face; the scene bind group samples it as a
        // cube. A 1x1x6 dummy stands in when there is no caster.
        let omni_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("omni-shadow-map"),
            size: wgpu::Extent3d {
                width: OMNI_SHADOW_MAP_SIZE,
                height: OMNI_SHADOW_MAP_SIZE,
                depth_or_array_layers: 6,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let omni_dummy_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("omni-shadow-dummy"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 6,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let omni_view = if omni_caster.is_some() {
            omni_tex.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::Cube),
                ..Default::default()
            })
        } else {
            omni_dummy_tex.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::Cube),
                ..Default::default()
            })
        };
        let shadow_uniform_buffer =
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("shadow-uniform"),
                    contents: bytemuck::cast_slice(&[shadow_uniforms]),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
        // The shadow pass reuses the vertex shader with the light
        // view-projection in binding 0. Its layout has only binding
        // 0 (it must not bind the shadow map it renders into).
        let shadow_uniforms_for_light = if let Some(caster) = shadow_caster_light {
            let vp = light_space_matrix_for_bounds(&caster, &bounds);
            LightingUniforms::new(vp, camera_position, &lights)
        } else {
            uniforms
        };
        let shadow_light_buffer =
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("shadow-light-uniform"),
                    contents: bytemuck::cast_slice(&[shadow_uniforms_for_light]),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
        let shadow_bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("shadow-bind-group"),
            layout: &self.shadow_bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: shadow_light_buffer.as_entire_binding(),
            }],
        });
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("view-proj-bind-group"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: shadow_uniform_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&shadow_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&shadow_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(&omni_view),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::Sampler(&shadow_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: frame_gen_uniform_buffer.as_entire_binding(),
                },
            ],
        });

        // Split visible objects into quads, placeholder cubes and imported meshes.
        // Quads are grouped by texture (one draw per texture): textured
        // sprites sample their PNG, everything else samples the white
        // fallback texture. The map key is the asset path, or "" for
        // the white texture.
        let mut quad_groups: Vec<(Arc<GpuTexture>, Vec<Instance>)> = Vec::new();
        let mut quad_group_indices: HashMap<String, usize> = HashMap::new();
        let push_quad = |groups: &mut Vec<(Arc<GpuTexture>, Vec<Instance>)>,
                         indices: &mut HashMap<String, usize>,
                         key: String,
                         texture: Arc<GpuTexture>,
                         inst: Instance| {
            let index = match indices.get(&key) {
                Some(&index) => index,
                None => {
                    let index = groups.len();
                    indices.insert(key, index);
                    groups.push((texture, Vec::new()));
                    index
                }
            };
            groups[index].1.push(inst);
        };
        let mut cube_instances: Vec<Instance> = Vec::new();
        let mut mesh_batches: Vec<MeshBatch> = Vec::new();
        let mut mesh_batch_indices: HashMap<String, usize> = HashMap::new();
        let mut resolved_meshes: HashMap<String, Option<Arc<GpuMesh>>> = HashMap::new();
        for obj in &scene.objects {
            if !obj.visible
                || deformed_surface.is_some_and(|(_, surface_object)| surface_object.id == obj.id)
            {
                continue;
            }
            let model = Mat4::trs(
                obj.position.x,
                obj.position.y,
                obj.position.z,
                obj.rotation.x,
                obj.rotation.y,
                obj.rotation.z,
                obj.scale.x,
                obj.scale.y,
                obj.scale.z,
            );
            // Albedo = placeholder hash colour x material base colour
            // (default material base colour is white, so the hash
            // colour shows through until the user sets a material).
            let hash = object_colour(&obj.name, obj.kind);
            let base = obj.material.base_colour;
            let mut inst = Instance {
                model: model.0,
                normal: model.normal_matrix(),
                colour: [hash[0] * base[0], hash[1] * base[1], hash[2] * base[2], 1.0],
                material: [
                    obj.material.metallic,
                    obj.material.roughness,
                    obj.material.emissive_strength,
                    material_code(obj.material.kind),
                ],
                render_params: [0.0; 4],
                prev_model: prev_model_for(&frame.prev_models, &obj.id, model),
            };
            let sort_depth = camera_distance(
                obj.position.x,
                obj.position.y,
                obj.position.z,
                camera_position,
            );
            match obj.kind {
                ObjectKind::Sprite2d | ObjectKind::Text => {
                    models.push((obj.id.clone(), model));
                    // Textured sprite: sample its PNG (instance
                    // colour is the material base colour only, so
                    // the texture pixels show through; render
                    // params select BLEND so PNG alpha is honoured
                    // by the quad pipeline). Anything without a
                    // usable texture keeps the hash colour on the
                    // white texture.
                    if obj.kind == ObjectKind::Sprite2d {
                        if let Some(asset) = obj.asset.as_deref() {
                            if let Some(texture) = self.sprite_texture_for_asset(asset)? {
                                inst.colour = [base[0], base[1], base[2], 1.0];
                                inst.render_params = [2.0, 0.0, 0.0, 0.0];
                                push_quad(
                                    &mut quad_groups,
                                    &mut quad_group_indices,
                                    asset.to_string(),
                                    texture,
                                    inst,
                                );
                                continue;
                            }
                        }
                    }
                    let white = Arc::new(self.white_texture.clone());
                    push_quad(
                        &mut quad_groups,
                        &mut quad_group_indices,
                        String::new(),
                        white,
                        inst,
                    );
                }
                ObjectKind::Model3d => {
                    models.push((obj.id.clone(), model));
                    let mesh = match obj.asset.as_deref() {
                        Some(asset) => {
                            if let Some(mesh) = resolved_meshes.get(asset) {
                                mesh.clone()
                            } else {
                                let mesh = self.gpu_mesh_for_asset(asset)?;
                                resolved_meshes.insert(asset.to_string(), mesh.clone());
                                mesh
                            }
                        }
                        None => None,
                    };
                    if let (Some(asset), Some(mesh)) = (obj.asset.as_deref(), mesh) {
                        // For imported meshes, use source material factors
                        // instead of the placeholder name tint when present.
                        // Unmaterialed primitives receive the name tint in
                        // their own per-primitive instance buffer below.
                        inst.colour = [base[0], base[1], base[2], 1.0];
                        if let Some(&index) = mesh_batch_indices.get(asset) {
                            mesh_batches[index].instances.push(inst);
                            mesh_batches[index].fallback_colours.push(hash);
                            mesh_batches[index].sort_depths.push(sort_depth);
                        } else {
                            let index = mesh_batches.len();
                            mesh_batch_indices.insert(asset.to_string(), index);
                            mesh_batches.push(MeshBatch {
                                mesh,
                                instances: vec![inst],
                                fallback_colours: vec![hash],
                                sort_depths: vec![sort_depth],
                            });
                        }
                    } else {
                        cube_instances.push(inst);
                    }
                }
                ObjectKind::Box3d => {
                    models.push((obj.id.clone(), model));
                    cube_instances.push(inst)
                }
                // Light objects are not drawn as geometry — their
                // gizmo is (see below). Record the gizmo's model
                // (same TRS the gizmo loop builds) so its velocity
                // tracks the light, not the untransformed object.
                ObjectKind::Light => {
                    models.push((
                        obj.id.clone(),
                        Mat4::trs(
                            obj.position.x,
                            obj.position.y,
                            obj.position.z,
                            0.0,
                            0.0,
                            0.0,
                            LIGHT_GIZMO_SIZE,
                            LIGHT_GIZMO_SIZE,
                            LIGHT_GIZMO_SIZE,
                        ),
                    ));
                }
                ObjectKind::Camera => {}
            }
        }

        // Light gizmos: a small unlit cube at each visible light
        // object's position, coloured by the light, so lights are
        // visible in the viewport. They ride the cube batch (no
        // extra draw call) and cast the same quad-shaped shadow
        // as any other cube when a shadow pass runs.
        for gizmo in light_gizmos(scene) {
            let model = Mat4::trs(
                gizmo.position[0],
                gizmo.position[1],
                gizmo.position[2],
                0.0,
                0.0,
                0.0,
                gizmo.size,
                gizmo.size,
                gizmo.size,
            );
            cube_instances.push(Instance {
                model: model.0,
                normal: model.normal_matrix(),
                colour: [gizmo.colour[0], gizmo.colour[1], gizmo.colour[2], 1.0],
                material: [0.0, 1.0, 0.0, 1.0],
                render_params: [0.0; 4],
                prev_model: prev_model_for(&frame.prev_models, &gizmo.object_id, model),
            });
        }

        let mut prepared_mesh_batches = Vec::with_capacity(mesh_batches.len());
        for batch in mesh_batches {
            let instance_count = u32::try_from(batch.instances.len())
                .context("mesh instance batch exceeds u32::MAX objects")?;
            let mut primitive_instance_buffers = Vec::new();
            let mut primitive_instance_buffer_indices =
                Vec::with_capacity(batch.mesh.primitives.len());
            for primitive in &batch.mesh.primitives {
                let mut instances = batch.instances.clone();
                for (instance, fallback_colour) in instances.iter_mut().zip(&batch.fallback_colours)
                {
                    apply_imported_pbr_factors(
                        instance,
                        *fallback_colour,
                        primitive.pbr_factors,
                        primitive.alpha_mode,
                        primitive.alpha_cutoff,
                        primitive.normal_scale,
                        primitive.use_normal_map,
                    );
                }
                let buffer = self
                    .device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("imported-primitive-instances"),
                        contents: bytemuck::cast_slice(&instances),
                        usage: wgpu::BufferUsages::VERTEX,
                    });
                let buffer_index = primitive_instance_buffers.len();
                primitive_instance_buffers.push(buffer);
                primitive_instance_buffer_indices.push(buffer_index);
            }
            prepared_mesh_batches.push(PreparedMeshBatch {
                mesh: batch.mesh,
                primitive_instance_buffers,
                primitive_instance_buffer_indices,
                instance_count,
                sort_depths: batch.sort_depths,
            });
        }

        let mut transparent_draws = Vec::new();
        for (batch_index, batch) in prepared_mesh_batches.iter().enumerate() {
            for (primitive_index, primitive) in batch.mesh.primitives.iter().enumerate() {
                if primitive.alpha_mode != ImportedAlphaMode::Blend {
                    continue;
                }
                for (instance_index, depth) in batch.sort_depths.iter().copied().enumerate() {
                    transparent_draws.push(TransparentDraw {
                        batch_index,
                        primitive_index,
                        instance_index: instance_index as u32,
                        depth,
                    });
                }
            }
        }
        transparent_draws.sort_by(|left, right| {
            right
                .depth
                .total_cmp(&left.depth)
                .then_with(|| left.batch_index.cmp(&right.batch_index))
                .then_with(|| left.primitive_index.cmp(&right.primitive_index))
                .then_with(|| left.instance_index.cmp(&right.instance_index))
        });

        let instance_buffer = |instances: &[Instance]| -> Option<wgpu::Buffer> {
            if instances.is_empty() {
                None
            } else {
                Some(
                    self.device
                        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("instances"),
                            contents: bytemuck::cast_slice(instances),
                            usage: wgpu::BufferUsages::VERTEX,
                        }),
                )
            }
        };
        // One instance buffer per quad texture group (a group
        // with no instances cannot exist — groups are only
        // created when an instance is pushed).
        let quad_group_buffers: Vec<(Arc<GpuTexture>, wgpu::Buffer, usize)> = quad_groups
            .iter()
            .map(|(texture, instances)| {
                (
                    Arc::clone(texture),
                    instance_buffer(instances).expect("quad group is non-empty"),
                    instances.len(),
                )
            })
            .collect();
        let cube_instance_buffer = instance_buffer(&cube_instances);

        // Tier-1 shadow pass (directional light only): render scene
        // depth from the light into the shadow map. Skipped entirely
        // when there is no shadow caster.
        if shadow_caster_light.is_some() {
            let mut shadow_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("shadow-pass"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &shadow_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                occlusion_query_set: None,
                timestamp_writes: None,
                multiview_mask: None,
            });
            shadow_pass.set_pipeline(&self.shadow_pipeline);
            shadow_pass.set_bind_group(0, &shadow_bind_group, &[]);
            shadow_pass.set_bind_group(1, &self.white_texture.bind_group, &[]);
            for (_, buf, count) in &quad_group_buffers {
                shadow_pass.set_vertex_buffer(0, self.quad_vertices.slice(..));
                shadow_pass.set_vertex_buffer(1, buf.slice(..));
                shadow_pass.draw(0..QUAD_VERTICES.len() as u32, 0..*count as u32);
                draw_calls += 1;
            }
            if let Some(buf) = &cube_instance_buffer {
                shadow_pass.set_vertex_buffer(0, self.cube_vertices.slice(..));
                shadow_pass.set_vertex_buffer(1, buf.slice(..));
                shadow_pass.draw(
                    0..CUBE_VERTICES.len() as u32,
                    0..cube_instances.len() as u32,
                );
                draw_calls += 1;
            }
            for batch in &prepared_mesh_batches {
                for (primitive_index, primitive) in batch.mesh.primitives.iter().enumerate() {
                    if primitive.alpha_mode == ImportedAlphaMode::Blend {
                        continue;
                    }
                    shadow_pass.set_bind_group(1, &primitive.texture_bind_group, &[]);
                    let instance_buffer_index =
                        batch.primitive_instance_buffer_indices[primitive_index];
                    shadow_pass.set_vertex_buffer(
                        1,
                        batch.primitive_instance_buffers[instance_buffer_index].slice(..),
                    );
                    shadow_pass.set_vertex_buffer(0, primitive.vertex_buffer.slice(..));
                    shadow_pass.set_index_buffer(
                        primitive.index_buffer.slice(..),
                        wgpu::IndexFormat::Uint32,
                    );
                    shadow_pass.draw_indexed(0..primitive.index_count, 0, 0..batch.instance_count);
                    draw_calls += 1;
                }
            }
            if let Some((surface, instance_buffer)) = &deformed_surface_draw {
                shadow_pass.set_vertex_buffer(0, surface.vertex_buffer.slice(..));
                shadow_pass.set_vertex_buffer(1, instance_buffer.slice(..));
                shadow_pass
                    .set_index_buffer(surface.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
                shadow_pass.draw_indexed(0..surface.index_count, 0, 0..1);
                draw_calls += 1;
            }
        }
        // Tier-1 omni shadow pass (point/spot cube): render scene
        // depth from the light into each of the six cube faces.
        // Skipped entirely when there is no omni caster.
        if let Some(omni) = &omni_caster {
            for face in 0..6 {
                let vp = omni_face_view_proj(omni, face);
                let face_uniforms = LightingUniforms::new(vp, camera_position, &lights);
                let face_buffer =
                    self.device
                        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("omni-shadow-face-uniform"),
                            contents: bytemuck::cast_slice(&[face_uniforms]),
                            usage: wgpu::BufferUsages::UNIFORM,
                        });
                let face_bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("omni-shadow-face-bind-group"),
                    layout: &self.shadow_bind_group_layout,
                    entries: &[wgpu::BindGroupEntry {
                        binding: 0,
                        resource: face_buffer.as_entire_binding(),
                    }],
                });
                let face_view = omni_tex.create_view(&wgpu::TextureViewDescriptor {
                    dimension: Some(wgpu::TextureViewDimension::D2),
                    base_array_layer: face as u32,
                    array_layer_count: Some(1),
                    ..Default::default()
                });
                let mut omni_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("omni-shadow-pass"),
                    color_attachments: &[],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &face_view,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(1.0),
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    occlusion_query_set: None,
                    timestamp_writes: None,
                    multiview_mask: None,
                });
                omni_pass.set_pipeline(&self.shadow_pipeline);
                omni_pass.set_bind_group(0, &face_bind_group, &[]);
                omni_pass.set_bind_group(1, &self.white_texture.bind_group, &[]);
                for (_, buf, count) in &quad_group_buffers {
                    omni_pass.set_vertex_buffer(0, self.quad_vertices.slice(..));
                    omni_pass.set_vertex_buffer(1, buf.slice(..));
                    omni_pass.draw(0..QUAD_VERTICES.len() as u32, 0..*count as u32);
                    draw_calls += 1;
                }
                if let Some(buf) = &cube_instance_buffer {
                    omni_pass.set_vertex_buffer(0, self.cube_vertices.slice(..));
                    omni_pass.set_vertex_buffer(1, buf.slice(..));
                    omni_pass.draw(
                        0..CUBE_VERTICES.len() as u32,
                        0..cube_instances.len() as u32,
                    );
                    draw_calls += 1;
                }
                for batch in &prepared_mesh_batches {
                    for (primitive_index, primitive) in batch.mesh.primitives.iter().enumerate() {
                        if primitive.alpha_mode == ImportedAlphaMode::Blend {
                            continue;
                        }
                        omni_pass.set_bind_group(1, &primitive.texture_bind_group, &[]);
                        let instance_buffer_index =
                            batch.primitive_instance_buffer_indices[primitive_index];
                        omni_pass.set_vertex_buffer(
                            1,
                            batch.primitive_instance_buffers[instance_buffer_index].slice(..),
                        );
                        omni_pass.set_vertex_buffer(0, primitive.vertex_buffer.slice(..));
                        omni_pass.set_index_buffer(
                            primitive.index_buffer.slice(..),
                            wgpu::IndexFormat::Uint32,
                        );
                        omni_pass.draw_indexed(
                            0..primitive.index_count,
                            0,
                            0..batch.instance_count,
                        );
                        draw_calls += 1;
                    }
                }
                if let Some((surface, instance_buffer)) = &deformed_surface_draw {
                    omni_pass.set_vertex_buffer(0, surface.vertex_buffer.slice(..));
                    omni_pass.set_vertex_buffer(1, instance_buffer.slice(..));
                    omni_pass.set_index_buffer(
                        surface.index_buffer.slice(..),
                        wgpu::IndexFormat::Uint32,
                    );
                    omni_pass.draw_indexed(0..surface.index_count, 0, 0..1);
                    draw_calls += 1;
                }
            }
        }
        // The scene pass renders into the HUD-less texture (or
        // straight into the presented target when the HUD is not
        // split, e.g. stereo). Colour only — the motion vectors
        // come from the separate velocity pass below, which
        // replays the same geometry. Depth is STORED (not
        // discarded) so the depth-extract pass can read it
        // afterwards, and so the velocity pass can depth-test
        // against it.
        let scene_view = scene_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let present_view =
            present_texture.create_view(&wgpu::TextureViewDescriptor::default());
        // The scene geometry, drawn by both the colour pass and
        // the velocity pass with their own pipeline triple: same
        // buffers, same draw calls, only the pipelines (and hence
        // the vertex layout + fragment stage) differ. The velocity
        // pipelines' layout reads position + model + previous
        // model from the same interleaved instance buffers.
        let mut draw_scene_geometry = |pass: &mut wgpu::RenderPass<'_>,
                                       quad: &wgpu::RenderPipeline,
                                       cube: &wgpu::RenderPipeline,
                                       mesh_blend: &wgpu::RenderPipeline| {
            pass.set_bind_group(0, &bind_group, &[]);
            pass.set_bind_group(1, &self.white_texture.bind_group, &[]);
            for (texture, buf, count) in &quad_group_buffers {
                pass.set_pipeline(quad);
                pass.set_bind_group(1, &texture.bind_group, &[]);
                pass.set_vertex_buffer(0, self.quad_vertices.slice(..));
                pass.set_vertex_buffer(1, buf.slice(..));
                pass.draw(0..QUAD_VERTICES.len() as u32, 0..*count as u32);
                draw_calls += 1;
            }
            if let Some(buf) = &cube_instance_buffer {
                // Cubes (and light gizmos) are untextured: rebind
                // the white texture — the quad loop above leaves
                // the last sprite's texture bound in group 1.
                pass.set_bind_group(1, &self.white_texture.bind_group, &[]);
                pass.set_pipeline(cube);
                pass.set_vertex_buffer(0, self.cube_vertices.slice(..));
                pass.set_vertex_buffer(1, buf.slice(..));
                pass.draw(
                    0..CUBE_VERTICES.len() as u32,
                    0..cube_instances.len() as u32,
                );
                draw_calls += 1;
            }
            pass.set_pipeline(cube);
            for batch in &prepared_mesh_batches {
                for (primitive_index, primitive) in batch.mesh.primitives.iter().enumerate() {
                    if primitive.alpha_mode == ImportedAlphaMode::Blend {
                        continue;
                    }
                    pass.set_bind_group(1, &primitive.texture_bind_group, &[]);
                    let instance_buffer_index =
                        batch.primitive_instance_buffer_indices[primitive_index];
                    pass.set_vertex_buffer(
                        1,
                        batch.primitive_instance_buffers[instance_buffer_index].slice(..),
                    );
                    pass.set_vertex_buffer(0, primitive.vertex_buffer.slice(..));
                    pass.set_index_buffer(
                        primitive.index_buffer.slice(..),
                        wgpu::IndexFormat::Uint32,
                    );
                    pass.draw_indexed(0..primitive.index_count, 0, 0..batch.instance_count);
                    draw_calls += 1;
                }
            }
            if let Some((surface, instance_buffer)) = &deformed_surface_draw {
                pass.set_pipeline(cube);
                pass.set_bind_group(1, &self.white_texture.bind_group, &[]);
                pass.set_vertex_buffer(0, surface.vertex_buffer.slice(..));
                pass.set_vertex_buffer(1, instance_buffer.slice(..));
                pass.set_index_buffer(surface.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..surface.index_count, 0, 0..1);
                draw_calls += 1;
            }
            pass.set_pipeline(mesh_blend);
            for draw in &transparent_draws {
                let batch = &prepared_mesh_batches[draw.batch_index];
                let primitive = &batch.mesh.primitives[draw.primitive_index];
                pass.set_bind_group(1, &primitive.texture_bind_group, &[]);
                let instance_buffer_index =
                    batch.primitive_instance_buffer_indices[draw.primitive_index];
                pass.set_vertex_buffer(
                    1,
                    batch.primitive_instance_buffers[instance_buffer_index].slice(..),
                );
                pass.set_vertex_buffer(0, primitive.vertex_buffer.slice(..));
                pass.set_index_buffer(primitive.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(
                    0..primitive.index_count,
                    0,
                    draw.instance_index..draw.instance_index + 1,
                );
                draw_calls += 1;
            }
        };
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("scene-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: if split_hud { &scene_view } else { &present_view },
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: scene.background[0] as f64,
                            g: scene.background[1] as f64,
                            b: scene.background[2] as f64,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                occlusion_query_set: None,
                timestamp_writes: None,
                multiview_mask: None,
            });
            draw_scene_geometry(&mut pass, &pipelines.quad, &pipelines.cube, &pipelines.mesh_blend);
        }

        // The velocity pass replays the scene geometry with the
        // motion-vector pipelines, depth-testing against the scene
        // depth the colour pass just wrote (depth write off), so
        // only the front-most visible surface writes a velocity.
        // Uncovered pixels stay (0, 0) from the clear.
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("velocity-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: velocity_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.0,
                            g: 0.0,
                            b: 0.0,
                            a: 0.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                occlusion_query_set: None,
                timestamp_writes: None,
                multiview_mask: None,
            });
            draw_scene_geometry(
                &mut pass,
                &self.velocity_pipelines.quad,
                &self.velocity_pipelines.cube,
                &self.velocity_pipelines.mesh_blend,
            );
        }

        // Composite the HUD-less scene onto the presented target
        // (split_hud only — the stereo path renders straight into
        // the presented target). The UI overlay pass below then
        // draws on top of the presented target, leaving the
        // HUD-less texture untouched for the frame-gen inputs.
        if split_hud {
            self.blit_texture(encoder, scene_texture, &present_view, present_format)?;
        }

        // Tessellate bounded vector overlays on the CPU, then upload their
        // generated triangle lists for the same topmost pass as UiRect.
        let vector_path_count = vector_paths
            .len()
            .checked_add(vector_strokes.len())
            .context("UI vector overlay path count overflow")?;
        if vector_path_count > MAX_UI_PATHS_PER_FRAME {
            bail!(
                "UI vector overlay has {vector_path_count} paths; maximum is {MAX_UI_PATHS_PER_FRAME}"
            );
        }
        let mut path_draws = Vec::with_capacity(vector_path_count);
        let mut total_path_vertices = 0usize;
        let mut total_path_indices = 0usize;
        let fill_geometries = vector_paths
            .iter()
            .map(|path| tessellate_ui_path(path).map(|geometry| (geometry, path.colour())));
        let stroke_geometries = vector_strokes
            .iter()
            .map(|path| tessellate_ui_stroke(path).map(|geometry| (geometry, path.colour())));
        for geometry_result in fill_geometries.chain(stroke_geometries) {
            let (geometry, colour) = geometry_result?;
            if geometry.indices.is_empty() {
                continue;
            }
            total_path_vertices = total_path_vertices
                .checked_add(geometry.vertices.len())
                .context("UI vector overlay vertex count overflow")?;
            total_path_indices = total_path_indices
                .checked_add(geometry.indices.len())
                .context("UI vector overlay index count overflow")?;
            if total_path_vertices > MAX_UI_PATH_VERTICES_PER_FRAME
                || total_path_indices > MAX_UI_PATH_INDICES_PER_FRAME
            {
                bail!(
                    "UI vector overlay exceeds geometry limits ({MAX_UI_PATH_VERTICES_PER_FRAME} vertices, {MAX_UI_PATH_INDICES_PER_FRAME} indices)"
                );
            }
            let index_count = u32::try_from(geometry.indices.len())
                .context("UI vector path index count exceeds u32::MAX")?;
            let vertex_buffer = self
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("ui-vector-path-vertices"),
                    contents: bytemuck::cast_slice(&geometry.vertices),
                    usage: wgpu::BufferUsages::VERTEX,
                });
            let index_buffer = self
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("ui-vector-path-indices"),
                    contents: bytemuck::cast_slice(&geometry.indices),
                    usage: wgpu::BufferUsages::INDEX,
                });
            let identity = Mat4::identity();
            let instance = Instance {
                model: identity.0,
                normal: identity.normal_matrix(),
                colour,
                material: [0.0, 1.0, 0.0, 1.0],
                render_params: [0.0; 4],
                // UI vector paths draw in the overlay pass, which
                // never writes velocity: previous == current.
                prev_model: identity.0,
            };
            let instance_buffer =
                self.device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("ui-vector-path-instance"),
                        contents: bytemuck::cast_slice(&[instance]),
                        usage: wgpu::BufferUsages::VERTEX,
                    });
            path_draws.push((vertex_buffer, index_buffer, instance_buffer, index_count));
        }

        // UI overlay pass: solid rects and filled paths over the scene.
        // Unlit material so the shader returns the colour directly.
        if !overlay.is_empty() || !path_draws.is_empty() {
            let ortho = Mat4::orthographic(0.0, width as f32, 0.0, height as f32, -1.0, 1.0);
            let overlay_uniforms = LightingUniforms::new(ortho, [0.0, 0.0, 0.0], &[]);
            let overlay_uniform_buffer =
                self.device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("overlay-uniform"),
                        contents: bytemuck::cast_slice(&[overlay_uniforms]),
                        usage: wgpu::BufferUsages::UNIFORM,
                    });
            let overlay_bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("overlay-bind-group"),
                layout: &self.bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: overlay_uniform_buffer.as_entire_binding(),
                    },
                    // Dummy shadow resources: the overlay shader
                    // declares the shadow bindings (light_count
                    // is 0, so it never samples them), but the
                    // layout requires all entries to be present.
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: shadow_uniform_buffer.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&shadow_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::Sampler(&shadow_sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::TextureView(&omni_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: wgpu::BindingResource::Sampler(&shadow_sampler),
                    },
                    // The overlay shader never reads the frame-gen
                    // uniforms, but the scene layout requires the
                    // entry to be present.
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: frame_gen_uniform_buffer.as_entire_binding(),
                    },
                ],
            });
            let rect_instances: Vec<Instance> = overlay
                .iter()
                .map(|r| {
                    let model = Mat4::trs(
                        r.x + r.width * 0.5,
                        r.y + r.height * 0.5,
                        0.0,
                        0.0,
                        0.0,
                        0.0,
                        r.width,
                        r.height,
                        1.0,
                    );
                    Instance {
                        model: model.0,
                        normal: model.normal_matrix(),
                        colour: r.colour,
                        material: [0.0, 1.0, 0.0, 1.0],
                        render_params: [0.0; 4],
                        // Overlay rects draw in the overlay pass,
                        // which never writes velocity: previous ==
                        // current.
                        prev_model: model.0,
                    }
                })
                .collect();
            let rect_buffer = if rect_instances.is_empty() {
                None
            } else {
                Some(
                    self.device
                        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("overlay-instances"),
                            contents: bytemuck::cast_slice(&rect_instances),
                            usage: wgpu::BufferUsages::VERTEX,
                        }),
                )
            };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("overlay-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &present_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                occlusion_query_set: None,
                timestamp_writes: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&pipelines.overlay);
            pass.set_bind_group(0, &overlay_bind_group, &[]);
            pass.set_bind_group(1, &self.white_texture.bind_group, &[]);
            if vector_paths_under_rects {
                for (vertex_buffer, index_buffer, instance_buffer, index_count) in &path_draws {
                    pass.set_vertex_buffer(0, vertex_buffer.slice(..));
                    pass.set_vertex_buffer(1, instance_buffer.slice(..));
                    pass.set_index_buffer(index_buffer.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..*index_count, 0, 0..1);
                    draw_calls += 1;
                }
            }
            if let Some(rect_buffer) = &rect_buffer {
                pass.set_vertex_buffer(0, self.quad_vertices.slice(..));
                pass.set_vertex_buffer(1, rect_buffer.slice(..));
                pass.draw(
                    0..QUAD_VERTICES.len() as u32,
                    0..rect_instances.len() as u32,
                );
                draw_calls += 1;
            }
            if !vector_paths_under_rects {
                for (vertex_buffer, index_buffer, instance_buffer, index_count) in &path_draws {
                    pass.set_vertex_buffer(0, vertex_buffer.slice(..));
                    pass.set_vertex_buffer(1, instance_buffer.slice(..));
                    pass.set_index_buffer(index_buffer.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..*index_count, 0, 0..1);
                    draw_calls += 1;
                }
            }
        }
        Ok(EncodedSceneFrame { draw_calls, models })
    }

    /// Like [`Renderer::render_to_image`], but draws solid-colour
    /// [`UiRect`]s on top of the frame afterwards (Android UI chrome).
    /// Rects are in screen-pixel coordinates with (0, 0) at the top
    /// left; they always draw on top (no depth test) and are drawn
    /// in order, so later rects cover earlier ones.
    pub fn render_to_image_with_overlay(
        &self,
        scene: &Scene,
        width: u32,
        height: u32,
        overlay: &[UiRect],
    ) -> Result<Vec<u8>> {
        self.render_to_image_with_overlay_and_paths(scene, width, height, overlay, &[])
    }

    /// Like [`Renderer::render_to_image_with_overlay`], but also draws filled
    /// [`UiPath`] shapes after the rectangles, in path-slice order.
    pub fn render_to_image_with_overlay_and_paths(
        &self,
        scene: &Scene,
        width: u32,
        height: u32,
        overlay: &[UiRect],
        paths: &[UiPath],
    ) -> Result<Vec<u8>> {
        self.render_to_image_with_overlay_and_vector_paths(
            scene,
            width,
            height,
            overlay,
            paths,
            &[],
        )
    }

    /// Like [`Renderer::render_to_image_with_overlay_and_paths`], but also
    /// draws stroked paths after all filled paths. Rectangles draw first.
    pub fn render_to_image_with_overlay_and_vector_paths(
        &self,
        scene: &Scene,
        width: u32,
        height: u32,
        overlay: &[UiRect],
        paths: &[UiPath],
        strokes: &[UiStrokePath],
    ) -> Result<Vec<u8>> {
        self.render_to_image_internal(
            scene,
            width,
            height,
            overlay,
            paths,
            strokes,
            None,
            None,
            &scene_camera_or_default(scene)?,
        )
    }

    /// Like [`Renderer::render_to_image_with_overlay_and_vector_paths`], but
    /// draws vector paths before the solid rectangle overlay. This is useful
    /// when script or scene annotations must remain below opaque UI chrome.
    pub fn render_to_image_with_paths_under_overlay(
        &self,
        scene: &Scene,
        width: u32,
        height: u32,
        overlay: &[UiRect],
        paths: &[UiPath],
        strokes: &[UiStrokePath],
    ) -> Result<Vec<u8>> {
        self.render_to_image_internal_with_path_order(
            scene,
            width,
            height,
            overlay,
            paths,
            strokes,
            None,
            None,
            true,
            &scene_camera_or_default(scene)?,
        )
    }

    /// Render `scene` together with one live FEM surface. `object` supplies
    /// the surface's transform and material; its local positions are uploaded
    /// for this frame, and a scene object with the same ID is replaced rather
    /// than drawn twice. This is the headless equivalent of
    /// [`Renderer::render_presented_with_deformed_surface`].
    pub fn render_to_image_with_deformed_surface(
        &self,
        scene: &Scene,
        width: u32,
        height: u32,
        object: &GameObject,
        surface: &DeformedSurfaceMesh,
    ) -> Result<Vec<u8>> {
        self.render_to_image_internal(
            scene,
            width,
            height,
            &[],
            &[],
            &[],
            None,
            Some((surface, object)),
            &scene_camera_or_default(scene)?,
        )
    }

    /// Render `scene`, then draw one decoded video frame fullscreen over
    /// it. The caller owns playback timing, audio, and decoder lifetime.
    pub fn render_to_image_with_video(
        &self,
        scene: &Scene,
        width: u32,
        height: u32,
        video_frame: &VideoFrame,
    ) -> Result<Vec<u8>> {
        self.render_to_image_internal(
            scene,
            width,
            height,
            &[],
            &[],
            &[],
            Some(video_frame),
            None,
            &scene_camera_or_default(scene)?,
        )
    }

    fn render_to_image_internal(
        &self,
        scene: &Scene,
        width: u32,
        height: u32,
        overlay: &[UiRect],
        vector_paths: &[UiPath],
        vector_strokes: &[UiStrokePath],
        video_frame: Option<&VideoFrame>,
        deformed_surface: Option<(&DeformedSurfaceMesh, &GameObject)>,
        camera: &SceneRenderCamera,
    ) -> Result<Vec<u8>> {
        self.render_to_image_internal_with_path_order(
            scene,
            width,
            height,
            overlay,
            vector_paths,
            vector_strokes,
            video_frame,
            deformed_surface,
            false,
            camera,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_to_image_internal_with_path_order(
        &self,
        scene: &Scene,
        width: u32,
        height: u32,
        overlay: &[UiRect],
        vector_paths: &[UiPath],
        vector_strokes: &[UiStrokePath],
        video_frame: Option<&VideoFrame>,
        deformed_surface: Option<(&DeformedSurfaceMesh, &GameObject)>,
        vector_paths_under_rects: bool,
        camera: &SceneRenderCamera,
    ) -> Result<Vec<u8>> {
        if let Some(frame) = video_frame {
            self.validate_video_frame(frame)?;
        }
        if width == 0 || height == 0 {
            bail!("render_to_image: width and height must be > 0");
        }
        if width > 4096 || height > 4096 {
            bail!("render_to_image: max dimension is 4096");
        }
        let view_proj = camera.view_projection(width as f32 / height as f32)?;
        // Frame-gen context: jitter (when enabled) is applied to
        // the projection here, so the scene renders jittered and
        // the velocity includes the jitter displacement.
        let frame = self.frame_gen_begin(camera, view_proj, width, height);

        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;

        let target = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen-target"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());

        // HUD-less scene target: the scene pass renders here; the
        // result is blitted onto `target` before the UI overlay
        // pass, so this texture stays free of UI/HUD/video for
        // the frame-gen inputs.
        let hudless = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen-hudless"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });

        // Motion-vector target: written by the velocity pass
        // (`vs_velocity`/`fs_velocity`), read by the FSR/DLSS passes.
        let velocity = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen-velocity"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: VELOCITY_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let velocity_view = velocity.create_view(&wgpu::TextureViewDescriptor::default());

        let depth = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen-depth"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth24Plus,
            // TEXTURE_BINDING: the depth-extract pass samples it
            // (the scene pass now STORES depth instead of
            // discarding it).
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let depth_view = depth.create_view(&wgpu::TextureViewDescriptor::default());

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("offscreen-encoder"),
            });
        let encoded = self.encode_scene_frame(
            &mut encoder,
            &hudless,
            &target,
            format,
            true,
            &depth_view,
            &velocity_view,
            scene,
            &frame,
            camera.position,
            overlay,
            vector_paths,
            vector_strokes,
            vector_paths_under_rects,
            deformed_surface,
            width,
            height,
            &self.headless_pipelines,
        )?;
        let mut draw_calls = encoded.draw_calls;
        if let Some(video) = video_frame {
            self.encode_video_frame(&mut encoder, &target_view, format, video)?;
            draw_calls += 1;
        }
        // Extract the depth input + snapshot the frame-gen inputs
        // before submit, so `frame_gen_inputs()` is populated by
        // the time this call returns.
        self.frame_gen_finish(
            &mut encoder,
            frame,
            encoded.models,
            &depth_view,
            &hudless,
            &velocity,
            format,
            width,
            height,
        )?;

        // Copy the texture to a staging buffer. Rows must be padded
        // to a multiple of COPY_BYTES_PER_ROW_ALIGNMENT (256).
        let bytes_per_row = width * 4;
        let padded_row = bytes_per_row.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback-staging"),
            size: (padded_row * height) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &target,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row),
                    rows_per_image: Some(height),
                },
            },
            size,
        );
        self.queue.submit(std::iter::once(encoder.finish()));
        self.last_draw_calls.store(draw_calls, Ordering::Relaxed);

        // Map and read back, stripping row padding.
        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .context("wgpu device poll failed during readback")?;
        rx.recv()
            .context("readback callback never fired")?
            .context("failed to map readback buffer")?;

        let mut pixels = Vec::with_capacity((bytes_per_row * height) as usize);
        {
            let data = slice
                .get_mapped_range()
                .context("failed to read mapped range")?;
            for y in 0..height as usize {
                let start = y * padded_row as usize;
                pixels.extend_from_slice(&data[start..start + bytes_per_row as usize]);
            }
        }
        staging.unmap();
        Ok(pixels)
    }

    /// Build a colour-pipeline set for `format` (same shader, layout
    /// and vertex buffers as the headless set).
    fn make_color_pipelines(&self, format: wgpu::TextureFormat) -> ColorPipelines {
        let vertex_buffers = vertex_buffer_layouts();
        ColorPipelines {
            quad: make_color_pipeline(
                &self.device,
                &self.shader,
                &self.scene_pipeline_layout,
                &vertex_buffers,
                "quad-pipeline",
                true,
                true,
                true,
                format,
            ),
            cube: make_color_pipeline(
                &self.device,
                &self.shader,
                &self.scene_pipeline_layout,
                &vertex_buffers,
                "cube-pipeline",
                true,
                false,
                true,
                format,
            ),
            mesh_blend: make_color_pipeline(
                &self.device,
                &self.shader,
                &self.scene_pipeline_layout,
                &vertex_buffers,
                "mesh-blend-pipeline",
                true,
                true,
                false,
                format,
            ),
            overlay: make_color_pipeline(
                &self.device,
                &self.shader,
                &self.scene_pipeline_layout,
                &vertex_buffers,
                "overlay-pipeline",
                false,
                false,
                false,
                format,
            ),
        }
    }

    /// The colour pipelines that match `format`: the headless set for
    /// `Rgba8UnormSrgb`, the lazily built surface set otherwise.
    fn pipelines_for(&self, format: wgpu::TextureFormat) -> Result<&ColorPipelines> {
        if format == wgpu::TextureFormat::Rgba8UnormSrgb {
            return Ok(&self.headless_pipelines);
        }
        match &self.surface_pipelines {
            Some((f, p)) if *f == format => Ok(p),
            _ => bail!(
                "surface pipelines missing for format {format:?} (create the presenter through Renderer::create_presenter)"
            ),
        }
    }

    /// Create a presentation surface from raw window/display handles
    /// and configure it at `width` x `height` — the surface-present
    /// path for a native window. On Android the handles come from
    /// the `ANativeWindow` behind `android-activity`'s
    /// `NativeWindow` (`window_handle().as_raw()` for the window
    /// handle, `RawDisplayHandle::Android(...)` for the display);
    /// desktop callers build them from their own window handle the
    /// same way. No desktop window dependency is added here.
    ///
    /// The format is the surface's preferred sRGB format
    /// (`Rgba8UnormSrgb` when the surface offers it, so the headless
    /// pipelines can be reused; otherwise the first sRGB format,
    /// with its own pipeline set built lazily). Present mode prefers
    /// `Fifo` (vsync) and falls back to the surface's first mode.
    ///
    /// Errors (never panics) when the size is zero, the adapter
    /// cannot present to the surface (no formats), or surface
    /// creation itself fails — e.g. an Android handle on a Linux
    /// host, where the driver has no `VK_KHR_android_surface`.
    ///
    /// # Safety
    ///
    /// The window behind the handles must stay alive and keep the
    /// same native window until the returned [`Presenter`] is
    /// dropped. The caller must drop the `Presenter` on window loss
    /// (before the window is destroyed) and recreate it for the
    /// next window. Both raw handles must be valid for the current
    /// platform and remain valid for the duration required by wgpu's
    /// surface implementation. Invalid or stale handles can cause
    /// undefined behavior inside the platform backend.
    pub unsafe fn create_presenter(
        &mut self,
        window: RawWindowHandle,
        display: RawDisplayHandle,
        width: u32,
        height: u32,
    ) -> Result<Presenter> {
        validate_surface_size(width, height, self.device.limits().max_texture_dimension_2d)
            .context("create_presenter: invalid surface size")?;
        // `create_surface_unsafe` yields a `Surface<'static>` here
        // because the target carries no lifetime; the safety
        // contract above (window outlives the Presenter) is what
        // makes that sound, and `create_presenter` is the only way
        // to obtain a `Presenter`.
        let surface = unsafe {
            self.instance
                .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                    raw_display_handle: Some(display),
                    raw_window_handle: window,
                })
        }
        .context("wgpu surface creation from raw window handle failed")?;
        self.presenter_for_surface(surface, width, height)
    }

    /// Configure a [`Presenter`] around an already-created
    /// `surface` (e.g. a browser canvas surface from
    /// `SurfaceTarget::Canvas`, which the caller created so the
    /// adapter request could be surface-compatible). Same format
    /// / present-mode selection and errors as
    /// [`create_presenter`]; the caller keeps the window/canvas
    /// alive for the `Presenter`'s lifetime.
    pub fn create_presenter_from_surface(
        &mut self,
        surface: wgpu::Surface<'static>,
        width: u32,
        height: u32,
    ) -> Result<Presenter> {
        validate_surface_size(width, height, self.device.limits().max_texture_dimension_2d)
            .context("create_presenter_from_surface: invalid surface size")?;
        self.presenter_for_surface(surface, width, height)
    }

    fn presenter_for_surface(
        &mut self,
        surface: wgpu::Surface<'static>,
        width: u32,
        height: u32,
    ) -> Result<Presenter> {
        let caps = surface.get_capabilities(&self.adapter);
        if caps.formats.is_empty() {
            bail!(
                "adapter '{}' cannot present to this surface (no surface formats)",
                self.adapter_info.name
            );
        }
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| *f == wgpu::TextureFormat::Rgba8UnormSrgb)
            .or_else(|| caps.formats.iter().copied().find(|f| f.is_srgb()))
            .unwrap_or(caps.formats[0]);
        let present_mode = caps
            .present_modes
            .iter()
            .copied()
            .find(|m| *m == wgpu::PresentMode::Fifo)
            .unwrap_or(
                caps.present_modes
                    .first()
                    .copied()
                    .unwrap_or(wgpu::PresentMode::Fifo),
            );
        let alpha_mode = caps
            .alpha_modes
            .first()
            .copied()
            .unwrap_or(wgpu::CompositeAlphaMode::Auto);
        if format != wgpu::TextureFormat::Rgba8UnormSrgb {
            let pipelines = self.make_color_pipelines(format);
            self.surface_pipelines = Some((format, pipelines));
        }
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width,
            height,
            present_mode,
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        surface.configure(&self.device, &config);
        Ok(Presenter {
            surface,
            config,
            presents: 0,
        })
    }

    /// Reconfigure `presenter` for a new size (window resize). The
    /// size is validated against zero and the device's maximum 2D
    /// texture dimension before it reaches `Surface::configure`, and
    /// a failed resize leaves the previous size in place. No-op cost
    /// when the size is unchanged.
    pub fn resize_presenter(
        &self,
        presenter: &mut Presenter,
        width: u32,
        height: u32,
    ) -> Result<()> {
        validate_surface_size(width, height, self.device.limits().max_texture_dimension_2d)
            .context("resize_presenter: invalid surface size")?;
        if presenter.config.width == width && presenter.config.height == height {
            return Ok(());
        }
        presenter.config.width = width;
        presenter.config.height = height;
        presenter.surface.configure(&self.device, &presenter.config);
        Ok(())
    }

    /// Render `scene` (+ `overlay` rects, as in
    /// [`Renderer::render_to_image_with_overlay`]) into the
    /// presenter's current surface texture and present it.
    ///
    /// Returns `Ok(true)` when a frame was presented (and the
    /// present count advanced by exactly one), `Ok(false)` when the
    /// frame was skipped because the surface timed out or is
    /// occluded (nothing presented, count unchanged — retry on the
    /// next frame). `Outdated`/`Lost` reconfigure and retry once;
    /// a `Lost` surface that stays lost is an error — the caller
    /// should drop the `Presenter` and recreate it from the live
    /// window (Android: window loss / `TerminateWindow`).
    pub fn render_presented(
        &self,
        presenter: &mut Presenter,
        scene: &Scene,
        overlay: &[UiRect],
    ) -> Result<bool> {
        self.render_presented_internal(presenter, scene, overlay, &[], &[], None, None)
    }

    /// Present the scene with rectangles and filled vector paths overlaid.
    /// Rectangles are drawn first; paths are then drawn in slice order.
    pub fn render_presented_with_overlay_and_paths(
        &self,
        presenter: &mut Presenter,
        scene: &Scene,
        overlay: &[UiRect],
        paths: &[UiPath],
    ) -> Result<bool> {
        self.render_presented_with_overlay_and_vector_paths(presenter, scene, overlay, paths, &[])
    }

    /// Present rectangles, filled paths, and stroked paths in that order.
    pub fn render_presented_with_overlay_and_vector_paths(
        &self,
        presenter: &mut Presenter,
        scene: &Scene,
        overlay: &[UiRect],
        paths: &[UiPath],
        strokes: &[UiStrokePath],
    ) -> Result<bool> {
        self.render_presented_internal(presenter, scene, overlay, paths, strokes, None, None)
    }

    /// Present vector paths beneath the solid rectangle overlay. Useful for
    /// script drawings that should not cover Android UI chrome.
    pub fn render_presented_with_paths_under_overlay(
        &self,
        presenter: &mut Presenter,
        scene: &Scene,
        overlay: &[UiRect],
        paths: &[UiPath],
        strokes: &[UiStrokePath],
    ) -> Result<bool> {
        self.render_presented_internal_with_path_order(
            presenter, scene, overlay, paths, strokes, None, None, true,
        )
    }

    /// Like [`Renderer::render_presented`], but draws one live FEM surface
    /// using `object` for its transform and material. Surface positions are
    /// uploaded each frame; a matching scene object ID is replaced instead
    /// of rendering its placeholder or imported asset as well.
    pub fn render_presented_with_deformed_surface(
        &self,
        presenter: &mut Presenter,
        scene: &Scene,
        overlay: &[UiRect],
        object: &GameObject,
        surface: &DeformedSurfaceMesh,
    ) -> Result<bool> {
        self.render_presented_internal(
            presenter,
            scene,
            overlay,
            &[],
            &[],
            None,
            Some((surface, object)),
        )
    }

    /// Like [`Renderer::render_presented`], but draws `video_frame`
    /// fullscreen after the scene and UI overlay. The frame covers the
    /// full target; callers can continue to render scene/UI once video stops.
    pub fn render_presented_with_video(
        &self,
        presenter: &mut Presenter,
        scene: &Scene,
        overlay: &[UiRect],
        video_frame: &VideoFrame,
    ) -> Result<bool> {
        self.render_presented_internal(presenter, scene, overlay, &[], &[], Some(video_frame), None)
    }

    fn render_presented_internal(
        &self,
        presenter: &mut Presenter,
        scene: &Scene,
        overlay: &[UiRect],
        vector_paths: &[UiPath],
        vector_strokes: &[UiStrokePath],
        video_frame: Option<&VideoFrame>,
        deformed_surface: Option<(&DeformedSurfaceMesh, &GameObject)>,
    ) -> Result<bool> {
        self.render_presented_internal_with_path_order(
            presenter,
            scene,
            overlay,
            vector_paths,
            vector_strokes,
            video_frame,
            deformed_surface,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_presented_internal_with_path_order(
        &self,
        presenter: &mut Presenter,
        scene: &Scene,
        overlay: &[UiRect],
        vector_paths: &[UiPath],
        vector_strokes: &[UiStrokePath],
        video_frame: Option<&VideoFrame>,
        deformed_surface: Option<(&DeformedSurfaceMesh, &GameObject)>,
        vector_paths_under_rects: bool,
    ) -> Result<bool> {
        if let Some(frame) = video_frame {
            self.validate_video_frame(frame)?;
        }
        let frame = match presenter.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f)
            | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                return Ok(false);
            }
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                presenter.surface.configure(&self.device, &presenter.config);
                match presenter.surface.get_current_texture() {
                    wgpu::CurrentSurfaceTexture::Success(f)
                    | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
                    wgpu::CurrentSurfaceTexture::Timeout
                    | wgpu::CurrentSurfaceTexture::Occluded => return Ok(false),
                    wgpu::CurrentSurfaceTexture::Outdated => {
                        bail!("surface still outdated after reconfigure")
                    }
                    wgpu::CurrentSurfaceTexture::Lost => {
                        bail!(
                            "surface lost; drop the Presenter and recreate it from the live window"
                        )
                    }
                    wgpu::CurrentSurfaceTexture::Validation => {
                        bail!("surface validation error acquiring a frame")
                    }
                }
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                bail!("surface validation error acquiring a frame")
            }
        };
        let (width, height) = (presenter.config.width, presenter.config.height);
        let pipelines = self.pipelines_for(presenter.config.format)?;
        let camera = scene_camera_or_default(scene)?;
        let view_proj = camera.view_projection(width as f32 / height as f32)?;
        let fg_frame = self.frame_gen_begin(&camera, view_proj, width, height);
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        // HUD-less scene target in the surface format (same
        // split as the headless path: scene renders here, is
        // blitted onto the swapchain texture, UI draws on top).
        let hudless = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("surface-hudless"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: presenter.config.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let velocity = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("surface-velocity"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: VELOCITY_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let velocity_view = velocity.create_view(&wgpu::TextureViewDescriptor::default());
        let depth = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("surface-depth"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth24Plus,
            // TEXTURE_BINDING: the depth-extract pass samples it.
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let depth_view = depth.create_view(&wgpu::TextureViewDescriptor::default());
        let frame_view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("surface-encoder"),
            });
        let encoded = self.encode_scene_frame(
            &mut encoder,
            &hudless,
            &frame.texture,
            presenter.config.format,
            true,
            &depth_view,
            &velocity_view,
            scene,
            &fg_frame,
            camera.position,
            overlay,
            vector_paths,
            vector_strokes,
            vector_paths_under_rects,
            deformed_surface,
            width,
            height,
            pipelines,
        )?;
        let mut draw_calls = encoded.draw_calls;
        if let Some(video_frame) = video_frame {
            self.encode_video_frame(
                &mut encoder,
                &frame_view,
                presenter.config.format,
                video_frame,
            )?;
            draw_calls += 1;
        }
        self.frame_gen_finish(
            &mut encoder,
            fg_frame,
            encoded.models,
            &depth_view,
            &hudless,
            &velocity,
            presenter.config.format,
            width,
            height,
        )?;
        self.queue.submit(std::iter::once(encoder.finish()));
        self.last_draw_calls.store(draw_calls, Ordering::Relaxed);
        self.queue.present(frame);
        presenter.presents += 1;
        Ok(true)
    }
}

/// Count pixels that differ from the given background RGBA colour by
/// more than `tolerance` per channel. Test helper, also handy for
/// screenshot assertions elsewhere.
pub fn count_non_background_pixels(pixels: &[u8], bg: [u8; 4], tolerance: u8) -> usize {
    pixels
        .chunks_exact(4)
        .filter(|px| {
            (px[0] as i32 - bg[0] as i32).abs() > tolerance as i32
                || (px[1] as i32 - bg[1] as i32).abs() > tolerance as i32
                || (px[2] as i32 - bg[2] as i32).abs() > tolerance as i32
                || (px[3] as i32 - bg[3] as i32).abs() > tolerance as i32
        })
        .count()
}

/// Approximate the background colour a clear of `scene.background`
/// produces in the returned RGBA8 pixels. The clear colour is given
/// in linear space and stored through an sRGB texture, so the bytes
/// are the sRGB encoding of the linear values.
pub fn expected_background_bytes(background: [f32; 3]) -> [u8; 4] {
    let enc = |c: f32| -> u8 {
        let s = if c <= 0.0031308 {
            c * 12.92
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        };
        (s.clamp(0.0, 1.0) * 255.0).round() as u8
    };
    [
        enc(background[0]),
        enc(background[1]),
        enc(background[2]),
        255,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surface_size_validation_rejects_zero_and_dimensions_over_limit() {
        assert!(validate_surface_size(1, 1, 4096).is_ok());
        assert!(validate_surface_size(4096, 4096, 4096).is_ok());
        assert!(validate_surface_size(0, 10, 4096).is_err());
        assert!(validate_surface_size(10, 0, 4096).is_err());
        assert!(validate_surface_size(4097, 10, 4096)
            .unwrap_err()
            .to_string()
            .contains("device limit 4096"));
        assert!(validate_surface_size(10, 4097, 4096).is_err());
    }
    use engine_core::{example_scene, GameObject, QualityMode, Scene};
    use softbody::{NeoHookeanMaterial, TetrahedralBody};

    fn blank_scene() -> Scene {
        Scene {
            name: "Blank".to_string(),
            objects: vec![],
            events: vec![],
            active_camera_id: None,
            background: [0.1, 0.12, 0.18],
            lighting_quality: engine_core::QualityMode::Auto,
            frame_gen: engine_core::FrameGenMode::Auto,
            respawn_point: None,
        }
    }

    #[test]
    fn lyon_vector_overlay_renders_filled_screen_space_geometry() {
        let renderer = Renderer::new().unwrap();
        let path = UiPath::builder([1.0, 0.0, 0.0, 1.0])
            .move_to(8.0, 8.0)
            .line_to(56.0, 8.0)
            .line_to(56.0, 56.0)
            .line_to(8.0, 56.0)
            .close()
            .build()
            .unwrap();

        let pixels = renderer
            .render_to_image_with_overlay_and_paths(&blank_scene(), 64, 64, &[], &[path])
            .unwrap();

        let inside = (32 * 64 + 32) * 4;
        assert_eq!(&pixels[inside..inside + 4], &[255, 0, 0, 255]);
        assert_eq!(renderer.last_draw_calls(), 1);
        assert_ne!(&pixels[0..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn lyon_vector_overlay_renders_open_stroke_geometry() {
        let renderer = Renderer::new().unwrap();
        let stroke = UiStrokePath::builder([0.0, 1.0, 0.0, 1.0])
            .width(8.0)
            .line_cap(crate::vector_path::LineCap::Round)
            .move_to(8.0, 32.0)
            .line_to(56.0, 32.0)
            .build()
            .unwrap();

        let pixels = renderer
            .render_to_image_with_overlay_and_vector_paths(
                &blank_scene(),
                64,
                64,
                &[],
                &[],
                &[stroke],
            )
            .unwrap();

        let on_stroke = (32 * 64 + 32) * 4;
        let outside_stroke = (20 * 64 + 32) * 4;
        assert_eq!(&pixels[on_stroke..on_stroke + 4], &[0, 255, 0, 255]);
        assert_ne!(
            &pixels[outside_stroke..outside_stroke + 4],
            &[0, 255, 0, 255]
        );
        assert_eq!(renderer.last_draw_calls(), 1);
    }

    #[test]
    fn vector_paths_under_overlay_leave_ui_rectangles_on_top() {
        let renderer = Renderer::new().unwrap();
        let stroke = UiStrokePath::builder([0.0, 1.0, 0.0, 1.0])
            .width(8.0)
            .move_to(8.0, 32.0)
            .line_to(56.0, 32.0)
            .build()
            .unwrap();
        let chrome = [UiRect::new(28.0, 28.0, 8.0, 8.0, [1.0, 0.0, 0.0, 1.0])];

        let pixels = renderer
            .render_to_image_with_paths_under_overlay(
                &blank_scene(),
                64,
                64,
                &chrome,
                &[],
                &[stroke],
            )
            .unwrap();

        let under_chrome = (32 * 64 + 32) * 4;
        let on_script_stroke = (32 * 64 + 20) * 4;
        assert_eq!(&pixels[under_chrome..under_chrome + 4], &[255, 0, 0, 255]);
        assert_eq!(
            &pixels[on_script_stroke..on_script_stroke + 4],
            &[0, 255, 0, 255]
        );
    }

    #[test]
    fn ordered_script_paths_keep_later_shapes_and_ui_chrome_on_top() {
        let renderer = Renderer::new().unwrap();
        let background = UiPath::builder([1.0, 0.0, 0.0, 1.0])
            .move_to(8.0, 8.0)
            .line_to(56.0, 8.0)
            .line_to(56.0, 56.0)
            .line_to(8.0, 56.0)
            .close()
            .build()
            .unwrap();
        // This filled quad is the Android host's ordered representation
        // for a straight line command of width 8 pixels.
        let line = UiPath::builder([0.0, 1.0, 0.0, 1.0])
            .move_to(8.0, 28.0)
            .line_to(56.0, 28.0)
            .line_to(56.0, 36.0)
            .line_to(8.0, 36.0)
            .close()
            .build()
            .unwrap();
        let later_rect = UiPath::builder([0.0, 0.0, 1.0, 1.0])
            .move_to(28.0, 28.0)
            .line_to(36.0, 28.0)
            .line_to(36.0, 36.0)
            .line_to(28.0, 36.0)
            .close()
            .build()
            .unwrap();
        let chrome = [UiRect::new(44.0, 28.0, 8.0, 8.0, [1.0, 1.0, 0.0, 1.0])];

        let pixels = renderer
            .render_to_image_with_paths_under_overlay(
                &blank_scene(),
                64,
                64,
                &chrome,
                &[background, line, later_rect],
                &[],
            )
            .unwrap();

        let on_later_line = (32 * 64 + 20) * 4;
        let on_later_rect = (32 * 64 + 32) * 4;
        let on_ui_chrome = (32 * 64 + 48) * 4;
        assert_eq!(&pixels[on_later_line..on_later_line + 4], &[0, 255, 0, 255]);
        assert_eq!(&pixels[on_later_rect..on_later_rect + 4], &[0, 0, 255, 255]);
        assert_eq!(&pixels[on_ui_chrome..on_ui_chrome + 4], &[255, 255, 0, 255]);
    }

    fn visible_fem_tetrahedron() -> TetrahedralBody {
        TetrahedralBody::new(
            vec![
                [-1.4, 0.0, -0.8],
                [1.4, 0.0, -0.8],
                [0.0, 2.6, -0.8],
                [0.0, 0.0, 1.8],
            ],
            vec![[0, 1, 2, 3]],
            NeoHookeanMaterial::new(20_000.0, 0.25, 1.0).unwrap(),
        )
        .unwrap()
    }

    fn changed_pixel_count(left: &[u8], right: &[u8]) -> usize {
        left.chunks_exact(4)
            .zip(right.chunks_exact(4))
            .filter(|(left, right)| {
                left.iter()
                    .zip(right.iter())
                    .any(|(a, b)| (*a).abs_diff(*b) > 4)
            })
            .count()
    }

    #[test]
    fn uploaded_deformed_fem_surface_is_visible_and_updates_with_node_positions() {
        let renderer = Renderer::new().unwrap();
        let mut scene = blank_scene();
        let object = GameObject::model_3d("fem-body", "FEM body", "models/fem.glb");
        scene.objects.push(object.clone());
        let blank_pixels = renderer.render_to_image(&blank_scene(), 192, 192).unwrap();

        let mut body = visible_fem_tetrahedron();
        let first_surface = body.deformed_surface_mesh().unwrap();
        let first_pixels = renderer
            .render_to_image_with_deformed_surface(&scene, 192, 192, &object, &first_surface)
            .unwrap();
        assert_eq!(
            renderer.last_draw_calls(),
            2,
            "the FEM surface replaces its scene object: one colour \
             call plus one velocity-pass call for the same geometry"
        );
        assert!(
            changed_pixel_count(&blank_pixels, &first_pixels) > 100,
            "uploaded FEM boundary should alter a visible region of the image"
        );

        let mut deformed_positions: Vec<[f32; 3]> =
            body.nodes.iter().map(|node| node.position).collect();
        deformed_positions[3] = [0.8, 0.35, 2.4];
        body.set_positions(&deformed_positions).unwrap();
        let deformed_surface = body.deformed_surface_mesh().unwrap();
        let deformed_pixels = renderer
            .render_to_image_with_deformed_surface(&scene, 192, 192, &object, &deformed_surface)
            .unwrap();
        assert!(
            changed_pixel_count(&first_pixels, &deformed_pixels) > 20,
            "a valid FEM deformation should update the uploaded GPU surface"
        );
        assert_eq!(
            renderer.last_draw_calls(),
            2,
            "one colour call plus one velocity-pass call for the deformed surface"
        );
    }

    fn glb_with_red_base_color_factor() -> Vec<u8> {
        let json = br#"{"asset":{"version":"2.0"},"scene":0,"scenes":[{"nodes":[0]}],"nodes":[{"mesh":0}],"meshes":[{"primitives":[{"attributes":{"POSITION":0},"material":0}]}],"materials":[{"pbrMetallicRoughness":{"baseColorFactor":[1.0,0.0,0.0,1.0],"metallicFactor":0.0,"roughnessFactor":1.0}}],"accessors":[{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[-2.0,-2.0,0.0],"max":[2.0,2.0,0.0]}],"bufferViews":[{"buffer":0,"byteLength":36}],"buffers":[{"byteLength":36}]}"#;
        let mut json_chunk = json.to_vec();
        while !json_chunk.len().is_multiple_of(4) {
            json_chunk.push(b' ');
        }

        let mut binary_chunk = Vec::with_capacity(36);
        for value in [-2.0f32, -2.0, 0.0, 2.0, -2.0, 0.0, 0.0, 2.0, 0.0] {
            binary_chunk.extend_from_slice(&value.to_le_bytes());
        }

        let total_length = 12 + 8 + json_chunk.len() + 8 + binary_chunk.len();
        let mut glb = Vec::with_capacity(total_length);
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total_length as u32).to_le_bytes());
        glb.extend_from_slice(&(json_chunk.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
        glb.extend_from_slice(&json_chunk);
        glb.extend_from_slice(&(binary_chunk.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x004E_4942u32.to_le_bytes());
        glb.extend_from_slice(&binary_chunk);
        glb
    }

    const PNG_GRAY_OPAQUE: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 104, 104, 104, 248,
        15, 0, 5, 132, 2, 128, 140, 205, 102, 38, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    const PNG_WHITE_TRANSPARENT: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 248, 255, 255, 63, 3,
        0, 8, 252, 2, 254, 167, 154, 160, 160, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    const PNG_WHITE_HALF_ALPHA: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 248, 255, 255, 127,
        3, 0, 9, 124, 3, 126, 78, 187, 27, 93, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    const PNG_RED_BLUE_TWO_TEXELS: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 2, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 244, 34, 127, 138, 0, 0, 0, 14, 73, 68, 65, 84, 120, 156, 99, 248, 207, 192, 0,
        66, 255, 1, 15, 249, 3, 253, 133, 17, 153, 118, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96,
        130,
    ];
    const PNG_MR_GREEN_ZERO_BLUE_HALF: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 96, 96, 104, 248, 15,
        0, 2, 4, 1, 128, 115, 13, 244, 48, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    const PNG_MR_GREEN_ONE_BLUE_HALF: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 96, 248, 223, 240,
        31, 0, 5, 1, 2, 127, 115, 121, 193, 72, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    const PNG_MR_GREEN_HALF_BLUE_ZERO: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 96, 104, 96, 248, 15,
        0, 2, 132, 1, 128, 250, 5, 86, 29, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    const PNG_MR_GREEN_HALF_BLUE_ONE: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 96, 104, 248, 255,
        31, 0, 4, 130, 2, 127, 231, 216, 90, 108, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    const PNG_NORMAL_TILTED_X: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 216, 223, 240, 255,
        63, 0, 7, 126, 3, 62, 52, 30, 71, 107, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];

    fn glb_with_base_color_texture(
        png: &[u8],
        alpha_mode: &str,
        alpha_cutoff: f32,
        tex_coords: [[f32; 2]; 3],
    ) -> Vec<u8> {
        let mut binary = Vec::new();
        for value in [-2.0f32, -2.0, 0.0, 2.0, -2.0, 0.0, 0.0, 2.0, 0.0] {
            binary.extend_from_slice(&value.to_le_bytes());
        }
        for uv in tex_coords {
            for value in uv {
                binary.extend_from_slice(&value.to_le_bytes());
            }
        }
        for index in [0u16, 1, 2] {
            binary.extend_from_slice(&index.to_le_bytes());
        }
        while binary.len() < 68 {
            binary.push(0);
        }
        let image_offset = binary.len();
        binary.extend_from_slice(png);
        while !binary.len().is_multiple_of(4) {
            binary.push(0);
        }
        let json = serde_json::json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0}],
            "meshes": [{"primitives": [{
                "attributes": {"POSITION": 0, "TEXCOORD_0": 1},
                "indices": 2,
                "material": 0
            }]}],
            "materials": [{
                "alphaMode": alpha_mode,
                "alphaCutoff": alpha_cutoff,
                "pbrMetallicRoughness": {
                    "baseColorFactor": [1.0, 1.0, 1.0, 1.0],
                    "baseColorTexture": {"index": 0, "texCoord": 0},
                    "metallicFactor": 0.0,
                    "roughnessFactor": 1.0
                }
            }],
            "textures": [{"sampler": 0, "source": 0}],
            "samplers": [{"magFilter": 9728, "minFilter": 9728, "wrapS": 33071, "wrapT": 33071}],
            "images": [{"bufferView": 3, "mimeType": "image/png"}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [-2.0, -2.0, 0.0], "max": [2.0, 2.0, 0.0]},
                {"bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC2", "min": [0.0, 0.0], "max": [1.0, 1.0]},
                {"bufferView": 2, "componentType": 5123, "count": 3, "type": "SCALAR"}
            ],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": 36},
                {"buffer": 0, "byteOffset": 36, "byteLength": 24},
                {"buffer": 0, "byteOffset": 60, "byteLength": 6},
                {"buffer": 0, "byteOffset": image_offset, "byteLength": png.len()}
            ],
            "buffers": [{"byteLength": binary.len()}]
        });
        let mut json_chunk = serde_json::to_vec(&json).unwrap();
        while !json_chunk.len().is_multiple_of(4) {
            json_chunk.push(b' ');
        }
        let total_length = 12 + 8 + json_chunk.len() + 8 + binary.len();
        let mut glb = Vec::with_capacity(total_length);
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total_length as u32).to_le_bytes());
        glb.extend_from_slice(&(json_chunk.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
        glb.extend_from_slice(&json_chunk);
        glb.extend_from_slice(&(binary.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x004E_4942u32.to_le_bytes());
        glb.extend_from_slice(&binary);
        glb
    }

    fn glb_with_metallic_roughness_texture(
        png: &[u8],
        metallic_roughness_uvs: [[f32; 2]; 3],
        metallic_factor: f32,
        roughness_factor: f32,
    ) -> Vec<u8> {
        let mut binary = Vec::new();
        for value in [-2.0f32, -2.0, 0.0, 2.0, -2.0, 0.0, 0.0, 2.0, 0.0] {
            binary.extend_from_slice(&value.to_le_bytes());
        }
        for _ in 0..3 {
            for value in [0.25f32, 0.5] {
                binary.extend_from_slice(&value.to_le_bytes());
            }
        }
        for uv in metallic_roughness_uvs {
            for value in uv {
                binary.extend_from_slice(&value.to_le_bytes());
            }
        }
        for index in [0u16, 1, 2] {
            binary.extend_from_slice(&index.to_le_bytes());
        }
        while !binary.len().is_multiple_of(4) {
            binary.push(0);
        }
        let image_offset = binary.len();
        binary.extend_from_slice(png);
        while !binary.len().is_multiple_of(4) {
            binary.push(0);
        }
        let json = serde_json::json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0}],
            "meshes": [{"primitives": [{
                "attributes": {"POSITION": 0, "TEXCOORD_0": 1, "TEXCOORD_1": 2},
                "indices": 3,
                "material": 0
            }]}],
            "materials": [{"pbrMetallicRoughness": {
                "baseColorFactor": [1.0, 1.0, 1.0, 1.0],
                "metallicFactor": metallic_factor,
                "roughnessFactor": roughness_factor,
                "metallicRoughnessTexture": {"index": 0, "texCoord": 1}
            }}],
            "textures": [{"sampler": 0, "source": 0}],
            "samplers": [{"magFilter": 9728, "minFilter": 9728, "wrapS": 33071, "wrapT": 33071}],
            "images": [{"bufferView": 4, "mimeType": "image/png"}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [-2.0, -2.0, 0.0], "max": [2.0, 2.0, 0.0]},
                {"bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC2"},
                {"bufferView": 2, "componentType": 5126, "count": 3, "type": "VEC2"},
                {"bufferView": 3, "componentType": 5123, "count": 3, "type": "SCALAR"}
            ],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": 36},
                {"buffer": 0, "byteOffset": 36, "byteLength": 24},
                {"buffer": 0, "byteOffset": 60, "byteLength": 24},
                {"buffer": 0, "byteOffset": 84, "byteLength": 6},
                {"buffer": 0, "byteOffset": image_offset, "byteLength": png.len()}
            ],
            "buffers": [{"byteLength": binary.len()}]
        });
        let mut json_chunk = serde_json::to_vec(&json).unwrap();
        while !json_chunk.len().is_multiple_of(4) {
            json_chunk.push(b' ');
        }
        let total_length = 12 + 8 + json_chunk.len() + 8 + binary.len();
        let mut glb = Vec::with_capacity(total_length);
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total_length as u32).to_le_bytes());
        glb.extend_from_slice(&(json_chunk.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
        glb.extend_from_slice(&json_chunk);
        glb.extend_from_slice(&(binary.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x004E_4942u32.to_le_bytes());
        glb.extend_from_slice(&binary);
        glb
    }

    fn glb_with_normal_texture(png: &[u8], normal_scale: f32) -> Vec<u8> {
        let mut binary = Vec::new();
        for value in [-2.0f32, -2.0, 0.0, 2.0, -2.0, 0.0, 0.0, 2.0, 0.0] {
            binary.extend_from_slice(&value.to_le_bytes());
        }
        for value in [0.0f32, 0.0, 1.0, 0.0, 0.5, 1.0] {
            binary.extend_from_slice(&value.to_le_bytes());
        }
        for index in [0u16, 1, 2] {
            binary.extend_from_slice(&index.to_le_bytes());
        }
        while binary.len() < 68 {
            binary.push(0);
        }
        let image_offset = binary.len();
        binary.extend_from_slice(png);
        while !binary.len().is_multiple_of(4) {
            binary.push(0);
        }
        let json = serde_json::json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0}],
            "meshes": [{"primitives": [{
                "attributes": {"POSITION": 0, "TEXCOORD_0": 1},
                "indices": 2,
                "material": 0
            }]}],
            "materials": [{
                "pbrMetallicRoughness": {
                    "baseColorFactor": [1.0, 1.0, 1.0, 1.0],
                    "metallicFactor": 0.0,
                    "roughnessFactor": 1.0
                },
                "normalTexture": {"index": 0, "texCoord": 0, "scale": normal_scale}
            }],
            "textures": [{"sampler": 0, "source": 0}],
            "samplers": [{"magFilter": 9728, "minFilter": 9728, "wrapS": 33071, "wrapT": 33071}],
            "images": [{"bufferView": 3, "mimeType": "image/png"}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [-2.0, -2.0, 0.0], "max": [2.0, 2.0, 0.0]},
                {"bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC2", "min": [0.0, 0.0], "max": [1.0, 1.0]},
                {"bufferView": 2, "componentType": 5123, "count": 3, "type": "SCALAR"}
            ],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": 36},
                {"buffer": 0, "byteOffset": 36, "byteLength": 24},
                {"buffer": 0, "byteOffset": 60, "byteLength": 6},
                {"buffer": 0, "byteOffset": image_offset, "byteLength": png.len()}
            ],
            "buffers": [{"byteLength": binary.len()}]
        });
        let mut json_chunk = serde_json::to_vec(&json).unwrap();
        while !json_chunk.len().is_multiple_of(4) {
            json_chunk.push(b' ');
        }
        let total_length = 12 + 8 + json_chunk.len() + 8 + binary.len();
        let mut glb = Vec::with_capacity(total_length);
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total_length as u32).to_le_bytes());
        glb.extend_from_slice(&(json_chunk.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
        glb.extend_from_slice(&json_chunk);
        glb.extend_from_slice(&(binary.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x004E_4942u32.to_le_bytes());
        glb.extend_from_slice(&binary);
        glb
    }

    #[test]
    fn asset_fingerprint_detects_same_size_rewrite_with_same_timestamp() {
        let modified = Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1));
        let original = b"v 0 0 0\n";
        let replacement = b"v 1 0 0\n";
        assert_eq!(original.len(), replacement.len());

        let cached = AssetFingerprint::from_contents(original, modified, &[]);
        let current = AssetFingerprint::from_contents(replacement, modified, &[]);
        assert_eq!(cached.file_size, current.file_size);
        assert_eq!(cached.modified, current.modified);
        assert_ne!(cached.content_hash, current.content_hash);
        assert_ne!(cached, current);

        let cached_sidecar =
            AssetFingerprint::from_contents(b"same glTF", modified, &[b"A".to_vec()]);
        let current_sidecar =
            AssetFingerprint::from_contents(b"same glTF", modified, &[b"B".to_vec()]);
        assert_eq!(cached_sidecar.file_size, current_sidecar.file_size);
        assert_eq!(cached_sidecar.modified, current_sidecar.modified);
        assert_ne!(cached_sidecar.content_hash, current_sidecar.content_hash);
        assert_ne!(cached_sidecar, current_sidecar);
    }

    #[test]
    fn imported_pbr_factors_replace_hash_tint_and_scale_surface_properties() {
        let mut instance = Instance {
            model: [0.0; 16],
            normal: [[0.0; 4]; 3],
            colour: [0.8, 0.6, 0.4, 1.0],
            material: [0.8, 0.5, 0.2, 3.0],
            render_params: [0.0; 4],
            prev_model: [0.0; 16],
        };
        apply_imported_pbr_factors(
            &mut instance,
            [0.1, 0.2, 0.3, 1.0],
            Some(ImportedPbrFactors {
                base_color_factor: [0.25, 0.5, 0.75, 0.5],
                metallic_factor: 0.25,
                roughness_factor: 0.6,
            }),
            ImportedAlphaMode::Mask,
            0.25,
            1.0,
            false,
        );
        assert_eq!(instance.colour, [0.2, 0.3, 0.3, 0.5]);
        assert_eq!(instance.material, [0.2, 0.3, 0.2, 3.0]);
        assert_eq!(instance.render_params, [1.0, 0.25, 1.0, 0.0]);

        let mut unmaterialed = Instance {
            colour: [0.8, 0.6, 0.4, 1.0],
            ..instance
        };
        apply_imported_pbr_factors(
            &mut unmaterialed,
            [0.5, 0.25, 0.125, 1.0],
            None,
            ImportedAlphaMode::Opaque,
            0.5,
            1.0,
            false,
        );
        assert_eq!(unmaterialed.colour, [0.4, 0.15, 0.05, 1.0]);
        assert_eq!(unmaterialed.material, instance.material);
    }

    #[test]
    fn headless_device_initializes() {
        let renderer = Renderer::new().expect("headless wgpu init must succeed");
        let info = renderer.adapter_info();
        assert!(!info.name.is_empty(), "adapter must have a name");
        eprintln!(
            "renderer adapter: {} ({:?}, {:?})",
            info.name, info.backend, info.device_type
        );
    }

    #[test]
    fn preferred_backend_order_is_vulkan_then_dx12_then_gl() {
        let order = preferred_backend_order();
        // Pin the exact strategy sequence: this is the single source
        // of truth `Renderer::new` reads, so the names must not
        // drift silently.
        let names: Vec<&str> = order.iter().map(|(n, _, _)| *n).collect();
        assert_eq!(
            names,
            [
                "vulkan",
                "vulkan/fallback",
                "dx12",
                "dx12/fallback",
                "any-backend/fallback",
                "gles",
            ],
            "strategy order must be Vulkan, then DX12, then fallback/GL"
        );
        // Order invariants (must hold even if strategy names change):
        // every Vulkan entry precedes every DX12 entry, and every
        // DX12 entry precedes every GL entry.
        let first = |backends: wgpu::Backends| order.iter().position(|(_, b, _)| *b == backends);
        let last = |backends: wgpu::Backends| order.iter().rposition(|(_, b, _)| *b == backends);
        assert!(
            last(wgpu::Backends::VULKAN).unwrap() < first(wgpu::Backends::DX12).unwrap(),
            "all Vulkan entries must precede all DX12 entries"
        );
        assert!(
            last(wgpu::Backends::DX12).unwrap() < first(wgpu::Backends::GL).unwrap(),
            "all DX12 entries must precede all GL entries"
        );
    }

    #[test]
    fn backend_instance_descriptor_uses_each_strategy_mask() {
        for (name, backends, _) in preferred_backend_order() {
            assert_eq!(
                backend_instance_descriptor(*backends).backends,
                *backends,
                "{name} must restrict adapter selection to its backend set"
            );
        }
    }

    #[test]
    fn renderer_selects_vulkan_adapter_on_this_vm() {
        // `Renderer::new` reads `preferred_backend_order()`, so with
        // Vulkan first it must pick the Vulkan adapter on this VM
        // (lavapipe ICD installed — see README). This pins the
        // end-to-end behaviour, not just the list contents.
        let renderer = Renderer::new().unwrap();
        let info = renderer.adapter_info();
        eprintln!(
            "renderer adapter: {} ({:?}, {:?})",
            info.name, info.backend, info.device_type
        );
        assert_eq!(
            info.backend,
            wgpu::Backend::Vulkan,
            "Vulkan-first order must select the Vulkan adapter here, got {:?}",
            info.backend
        );
    }

    #[test]
    fn blank_frame_renders_background() {
        let renderer = Renderer::new().unwrap();
        let scene = blank_scene();
        let px = renderer.render_to_image(&scene, 64, 64).unwrap();
        assert_eq!(px.len(), 64 * 64 * 4, "RGBA8 pixel count");
        let bg = expected_background_bytes(scene.background);
        let non_bg = count_non_background_pixels(&px, bg, 4);
        assert_eq!(
            non_bg, 0,
            "blank scene must be all background, got {non_bg} other pixels"
        );
    }

    #[test]
    fn camera_aware_rendering_changes_pixels_and_keeps_default_compatible() {
        let renderer = Renderer::new().unwrap();
        let mut scene = blank_scene();
        scene.objects.push(GameObject::model_3d(
            "camera-test-box",
            "Camera Test Box",
            "models/missing-camera-test-box.glb",
        ));

        let legacy = renderer.render_to_image(&scene, 128, 128).unwrap();
        let default_camera = RenderCamera::default();
        let explicit_default = renderer
            .render_to_image_with_camera(&scene, 128, 128, &default_camera)
            .unwrap();
        assert_eq!(legacy, explicit_default, "legacy rendering keeps its view");

        let panned_camera = RenderCamera {
            target: [2.0, 0.5, 0.0],
            ..default_camera
        };
        let panned = renderer
            .render_to_image_with_camera(&scene, 128, 128, &panned_camera)
            .unwrap();
        assert_ne!(
            legacy, panned,
            "changing the camera target must change the rendered image"
        );

        let invalid_camera = RenderCamera {
            position: default_camera.target,
            ..default_camera
        };
        assert!(renderer
            .render_to_image_with_camera(&scene, 128, 128, &invalid_camera)
            .is_err());
    }

    #[test]
    fn scene_camera_resolves_transform_and_projection_settings() {
        let mut scene = blank_scene();
        assert_eq!(render_camera_for_scene(&scene).unwrap(), None);

        let mut camera = GameObject::camera_object("main-camera", "Main Camera");
        camera.position = engine_core::Vec3::new(1.0, 2.0, 3.0);
        camera.rotation.y = std::f32::consts::FRAC_PI_2;
        camera.camera_settings = Some(engine_core::CameraSettings {
            projection: CameraProjection::Perspective,
            vertical_fov_degrees: 70.0,
            orthographic_height: 10.0,
            near_plane: 0.25,
            far_plane: 400.0,
        });
        scene.objects.push(camera);
        scene.active_camera_id = Some("main-camera".to_string());

        let resolved = render_camera_for_scene(&scene).unwrap().unwrap();
        assert_eq!(resolved.position, [1.0, 2.0, 3.0]);
        assert!((resolved.target[0] - 0.0).abs() < 1.0e-6);
        assert!((resolved.target[1] - 2.0).abs() < 1.0e-6);
        assert!((resolved.target[2] - 3.0).abs() < 1.0e-6);
        assert!((resolved.up[0] - 0.0).abs() < 1.0e-6);
        assert!((resolved.up[1] - 1.0).abs() < 1.0e-6);
        assert_eq!(resolved.vertical_fov_degrees, 70.0);
        assert_eq!(resolved.near_plane, 0.25);
        assert_eq!(resolved.far_plane, 400.0);
    }

    #[test]
    fn orthographic_projection_is_distance_invariant_and_uses_aspect_and_webgpu_depth() {
        let mut scene = blank_scene();
        let mut camera = GameObject::camera_object("ortho", "Orthographic Camera");
        camera.camera_settings = Some(engine_core::CameraSettings {
            projection: CameraProjection::Orthographic,
            vertical_fov_degrees: 60.0,
            orthographic_height: 8.0,
            near_plane: 0.1,
            far_plane: 100.0,
        });
        scene.objects.push(camera);
        scene.active_camera_id = Some("ortho".to_string());

        let view = resolved_scene_camera(&scene).unwrap().unwrap();
        let matrix = view.view_projection(2.0).unwrap();
        assert!((matrix.0[0] - 0.125).abs() < 1.0e-6);
        assert!((matrix.0[5] - 0.25).abs() < 1.0e-6);

        let ndc = |point: [f32; 3]| {
            let clip = [
                matrix.0[0] * point[0]
                    + matrix.0[4] * point[1]
                    + matrix.0[8] * point[2]
                    + matrix.0[12],
                matrix.0[1] * point[0]
                    + matrix.0[5] * point[1]
                    + matrix.0[9] * point[2]
                    + matrix.0[13],
                matrix.0[2] * point[0]
                    + matrix.0[6] * point[1]
                    + matrix.0[10] * point[2]
                    + matrix.0[14],
                matrix.0[3] * point[0]
                    + matrix.0[7] * point[1]
                    + matrix.0[11] * point[2]
                    + matrix.0[15],
            ];
            [clip[0] / clip[3], clip[1] / clip[3], clip[2] / clip[3]]
        };

        let near = ndc([0.0, 0.0, -0.1]);
        let far = ndc([0.0, 0.0, -100.0]);
        assert!(near[2].abs() < 1.0e-5, "near plane maps to WebGPU z=0");
        assert!(
            (far[2] - 1.0).abs() < 1.0e-5,
            "far plane maps to WebGPU z=1"
        );

        let ortho_near_x = ndc([1.0, 0.0, -1.0])[0];
        let ortho_far_x = ndc([1.0, 0.0, -9.0])[0];
        assert!((ortho_near_x - ortho_far_x).abs() < 1.0e-6);

        let perspective = SceneRenderCamera {
            projection: SceneProjection::Perspective {
                vertical_fov_degrees: 60.0,
            },
            ..view
        }
        .view_projection(2.0)
        .unwrap();
        let perspective_ndc_x = |point: [f32; 3]| {
            let clip_x = perspective.0[0] * point[0]
                + perspective.0[4] * point[1]
                + perspective.0[8] * point[2]
                + perspective.0[12];
            let clip_w = perspective.0[3] * point[0]
                + perspective.0[7] * point[1]
                + perspective.0[11] * point[2]
                + perspective.0[15];
            clip_x / clip_w
        };
        let perspective_near_x = perspective_ndc_x([1.0, 0.0, -1.0]);
        let perspective_far_x = perspective_ndc_x([1.0, 0.0, -9.0]);
        assert!((perspective_near_x - perspective_far_x).abs() > 0.1);
    }

    #[test]
    fn orthographic_projection_validates_height_but_ignores_perspective_fov() {
        let mut scene = blank_scene();
        let mut camera = GameObject::camera_object("ortho", "Orthographic Camera");
        camera.camera_settings = Some(engine_core::CameraSettings {
            projection: CameraProjection::Orthographic,
            vertical_fov_degrees: f32::NAN,
            orthographic_height: 8.0,
            near_plane: 0.1,
            far_plane: 100.0,
        });
        scene.objects.push(camera);
        scene.active_camera_id = Some("ortho".to_string());
        assert!(resolved_scene_camera(&scene)
            .unwrap()
            .unwrap()
            .view_projection(1.0)
            .is_ok());

        scene.objects[0]
            .camera_settings
            .as_mut()
            .unwrap()
            .orthographic_height = 0.0;
        assert!(resolved_scene_camera(&scene)
            .unwrap_err()
            .to_string()
            .contains("orthographic height"));

        scene.objects[0]
            .camera_settings
            .as_mut()
            .unwrap()
            .orthographic_height = f32::from_bits(1);
        assert!(resolved_scene_camera(&scene).is_err());
    }

    #[test]
    fn scene_camera_rejects_missing_ambiguous_wrong_kind_and_invalid_projection() {
        let mut scene = blank_scene();
        scene.active_camera_id = Some("missing".to_string());
        assert!(render_camera_for_scene(&scene)
            .unwrap_err()
            .to_string()
            .contains("does not match"));

        scene
            .objects
            .push(GameObject::model_3d("wrong-kind", "Model", ""));
        scene.active_camera_id = Some("wrong-kind".to_string());
        assert!(render_camera_for_scene(&scene)
            .unwrap_err()
            .to_string()
            .contains("non-camera"));

        scene
            .objects
            .push(GameObject::camera_object("duplicate", "Camera A"));
        scene
            .objects
            .push(GameObject::camera_object("duplicate", "Camera B"));
        scene.active_camera_id = Some("duplicate".to_string());
        assert!(render_camera_for_scene(&scene)
            .unwrap_err()
            .to_string()
            .contains("multiple"));

        scene.objects.truncate(3);
        scene.active_camera_id = Some("duplicate".to_string());
        scene.objects[2].camera_settings = Some(engine_core::CameraSettings {
            projection: CameraProjection::Perspective,
            vertical_fov_degrees: 180.0,
            orthographic_height: 10.0,
            near_plane: 0.1,
            far_plane: 100.0,
        });
        assert!(render_camera_for_scene(&scene).is_err());
    }

    #[test]
    fn default_render_paths_use_active_scene_camera_but_explicit_camera_overrides_it() {
        let renderer = Renderer::new().unwrap();
        let mut scene = blank_scene();
        scene.objects.push(GameObject::model_3d(
            "scene-camera-test-box",
            "Scene Camera Test Box",
            "models/missing-scene-camera-test-box.glb",
        ));
        let legacy = renderer.render_to_image(&scene, 128, 128).unwrap();

        let mut camera = GameObject::camera_object("main-camera", "Main Camera");
        camera.position = engine_core::Vec3::new(0.0, 0.5, 9.0);
        scene.objects.push(camera);
        scene.active_camera_id = Some("main-camera".to_string());

        let selected_perspective = renderer.render_to_image(&scene, 128, 128).unwrap();
        assert_ne!(
            legacy, selected_perspective,
            "selected scene camera changes the view"
        );

        scene.objects[1].camera_settings = Some(engine_core::CameraSettings {
            projection: CameraProjection::Orthographic,
            vertical_fov_degrees: 55.0,
            orthographic_height: 4.0,
            near_plane: 0.1,
            far_plane: 100.0,
        });
        let selected_orthographic = renderer.render_to_image(&scene, 128, 128).unwrap();
        assert_ne!(
            selected_perspective, selected_orthographic,
            "standard scene rendering must apply the selected orthographic projection"
        );
        assert!(render_camera_for_scene(&scene).is_err());

        let explicit_legacy = renderer
            .render_to_image_with_camera(&scene, 128, 128, &RenderCamera::default())
            .unwrap();
        assert_eq!(
            legacy, explicit_legacy,
            "explicit camera overrides selection"
        );
    }

    #[test]
    fn mock_playback_frame_is_uploaded_and_composited_fullscreen() {
        use video::{MockDecoder, VideoAsset, VideoFrame, VideoPlaybackSession, VideoPlayer};

        let mut session = VideoPlaybackSession::new(
            VideoPlayer::new(VideoAsset::new("mock", "cutscenes/mock.mp4").unwrap()),
            MockDecoder::with_frames(vec![VideoFrame {
                rgba: vec![0, 255, 0, 255],
                width: 1,
                height: 1,
                timestamp_secs: 0.0,
            }]),
        );
        session.open().unwrap();
        let renderer = Renderer::new().unwrap();
        let pixels = renderer
            .render_to_image_with_video(&blank_scene(), 32, 32, session.latest_frame().unwrap())
            .unwrap();
        let center = (16 * 32 + 16) * 4;
        assert!(pixels[center] < 10 && pixels[center + 1] > 240 && pixels[center + 2] < 10);
        assert_eq!(
            renderer.last_draw_calls(),
            1,
            "video records one fullscreen draw"
        );
    }

    #[test]
    #[cfg(not(target_family = "wasm"))]
    fn real_ffmpeg_playback_frames_render_with_their_pts() {
        use std::process::Command;
        use std::time::{SystemTime, UNIX_EPOCH};
        use video::{FfmpegCliDecoder, VideoAsset, VideoPlaybackSession, VideoPlayer};

        if !FfmpegCliDecoder::is_available() {
            eprintln!("SKIP real FFmpeg renderer test: ffmpeg and ffprobe are unavailable");
            return;
        }
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let temp_dir = std::env::temp_dir().join(format!(
            "stanbeyond-renderer-video-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let clip = temp_dir.join("red-blue.mp4");
        let output = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=16x16:r=2:d=0.5",
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=16x16:r=2:d=0.5",
                "-filter_complex",
                "[0:v][1:v]concat=n=2:v=1:a=0",
                "-frames:v",
                "2",
                "-c:v",
                "mpeg4",
                "-y",
            ])
            .arg(&clip)
            .output()
            .expect("ffmpeg is available");
        assert!(
            output.status.success(),
            "could not create test MP4: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let asset = VideoAsset::new("red-blue", clip.to_string_lossy().into_owned()).unwrap();
        let mut session =
            VideoPlaybackSession::new(VideoPlayer::new(asset), FfmpegCliDecoder::new());
        session.open().unwrap();
        let first = session.latest_frame().unwrap();
        assert!(first.timestamp_secs.abs() < 0.01);
        let renderer = Renderer::new().unwrap();
        let scene = blank_scene();
        let first_pixels = renderer
            .render_to_image_with_video(&scene, 32, 32, first)
            .unwrap();
        let center = (16 * 32 + 16) * 4;
        assert!(
            first_pixels[center] > 200
                && first_pixels[center + 1] < 30
                && first_pixels[center + 2] < 30,
            "first decoded frame should render red, got {:?}",
            &first_pixels[center..center + 4]
        );

        session.play().unwrap();
        session.step(0.5).unwrap();
        let second = session.latest_frame().unwrap();
        assert!((second.timestamp_secs - 0.5).abs() < 0.01);
        let second_pixels = renderer
            .render_to_image_with_video(&scene, 32, 32, second)
            .unwrap();
        assert!(
            second_pixels[center] < 30
                && second_pixels[center + 1] < 30
                && second_pixels[center + 2] > 200,
            "second decoded frame should render blue, got {:?}",
            &second_pixels[center..center + 4]
        );
        session.close();
        std::fs::remove_dir_all(&temp_dir).unwrap();
    }

    #[test]
    fn reports_device_limits_and_actual_draw_commands() {
        let renderer = Renderer::new().unwrap();
        assert!(renderer.device_limits().max_texture_dimension_2d > 0);

        let mut scene = blank_scene();
        renderer.render_to_image(&scene, 64, 64).unwrap();
        assert_eq!(renderer.last_draw_calls(), 0);

        scene
            .objects
            .push(GameObject::sprite_2d("s1", "Hero", "sprites/hero.png"));
        scene
            .objects
            .push(GameObject::model_3d("m1", "Crate", "models/crate.glb"));
        renderer.render_to_image(&scene, 64, 64).unwrap();
        assert_eq!(
            renderer.last_draw_calls(),
            4,
            "one colour call per batched geometry group, plus one \
             velocity-pass call per group (the velocity pass replays \
             the same geometry)"
        );

        renderer
            .render_to_image_with_overlay(
                &scene,
                64,
                64,
                &[UiRect::new(0.0, 0.0, 16.0, 16.0, [0.2, 0.4, 0.6, 1.0])],
            )
            .unwrap();
        assert_eq!(
            renderer.last_draw_calls(),
            5,
            "overlay adds one draw call to the four geometry calls \
             (two colour + two velocity-pass)"
        );
    }

    #[test]
    fn scene_with_objects_draws_non_background_pixels() {
        let renderer = Renderer::new().unwrap();
        let scene = example_scene();
        let px = renderer.render_to_image(&scene, 256, 256).unwrap();
        assert_eq!(px.len(), 256 * 256 * 4);
        let bg = expected_background_bytes(scene.background);
        let non_bg = count_non_background_pixels(&px, bg, 4);
        assert!(
            non_bg > 100,
            "example scene should draw visible objects, only {non_bg} non-bg pixels"
        );
        eprintln!(
            "example scene: {non_bg} non-background pixels of {}",
            256 * 256
        );
    }

    #[test]
    fn hidden_objects_are_not_drawn() {
        let renderer = Renderer::new().unwrap();
        let mut scene = example_scene();
        for obj in &mut scene.objects {
            obj.visible = false;
        }
        let px = renderer.render_to_image(&scene, 128, 128).unwrap();
        let bg = expected_background_bytes(scene.background);
        assert_eq!(count_non_background_pixels(&px, bg, 4), 0);
    }

    #[test]
    fn sprite_and_box_both_drawn() {
        let renderer = Renderer::new().unwrap();
        let mut scene = blank_scene();
        scene
            .objects
            .push(GameObject::sprite_2d("s1", "Hero", "sprites/hero.png"));
        scene
            .objects
            .push(GameObject::model_3d("b1", "Crate", "models/crate.glb"));
        let px = renderer.render_to_image(&scene, 256, 256).unwrap();
        let bg = expected_background_bytes(scene.background);
        let non_bg = count_non_background_pixels(&px, bg, 4);
        assert!(non_bg > 100, "sprite + box should both draw, got {non_bg}");
    }

    #[test]
    fn invalid_sizes_are_rejected() {
        let renderer = Renderer::new().unwrap();
        assert!(renderer.render_to_image(&blank_scene(), 0, 64).is_err());
        assert!(renderer.render_to_image(&blank_scene(), 64, 0).is_err());
        assert!(renderer.render_to_image(&blank_scene(), 5000, 64).is_err());
    }

    #[test]
    fn object_colours_are_deterministic_and_distinct() {
        let a = object_colour("Coin", ObjectKind::Sprite2d);
        let b = object_colour("Coin", ObjectKind::Sprite2d);
        let c = object_colour("Tree", ObjectKind::Model3d);
        assert_eq!(a, b, "same name must give same colour");
        assert_ne!(a, c, "different names should differ");
    }

    #[test]
    fn scene_with_directional_and_point_light_renders_non_blank() {
        use engine_core::{GameObject, Light};
        let renderer = Renderer::new().unwrap();
        let mut scene = blank_scene();
        scene
            .objects
            .push(GameObject::sprite_2d("s1", "Hero", "sprites/hero.png"));
        scene
            .objects
            .push(GameObject::model_3d("b1", "Crate", "models/crate.glb"));
        scene.objects.push(GameObject::light_object(
            "l1",
            "Sun",
            Light::directional(1.2),
        ));
        let mut lamp = GameObject::light_object("l2", "Lamp", Light::point(2.0, 10.0));
        lamp.position = engine_core::Vec3::new(2.0, 2.0, 3.0);
        scene.objects.push(lamp);
        let px = renderer.render_to_image(&scene, 256, 256).unwrap();
        assert_eq!(px.len(), 256 * 256 * 4);
        let bg = expected_background_bytes(scene.background);
        let non_bg = count_non_background_pixels(&px, bg, 4);
        assert!(
            non_bg > 100,
            "lit scene should draw visible objects, only {non_bg} non-bg pixels"
        );
    }

    #[test]
    fn shadow_map_darkens_ground_behind_occluder() {
        use engine_core::{GameObject, Light, Vec3};
        let renderer = Renderer::new().unwrap();
        // Ground slab + a tall occluder + one tilted directional
        // light. The shadow falls toward the camera (+Z), onto
        // ground the camera can see.
        let scene_with_shadow = |shadows: bool| -> Scene {
            let mut scene = blank_scene();
            let mut ground = GameObject::model_3d("g1", "Ground", "models/ground.glb");
            ground.position = Vec3::new(0.0, 0.0, 0.0);
            ground.scale = Vec3::new(10.0, 0.2, 10.0);
            scene.objects.push(ground);
            let mut tower = GameObject::model_3d("t1", "Tower", "models/tower.glb");
            tower.position = Vec3::new(0.0, 1.5, 0.0);
            tower.scale = Vec3::new(1.0, 3.0, 1.0);
            scene.objects.push(tower);
            let mut sun = GameObject::light_object(
                "l1",
                "Sun",
                Light {
                    light_type: engine_core::LightType::Directional,
                    intensity: 1.5,
                    colour: [1.0, 1.0, 1.0],
                    shadows,
                    range: 0.0,
                    angle_deg: 0.0,
                },
            );
            sun.position = Vec3::new(0.0, 5.0, 0.0);
            sun.rotation = Vec3::new(-0.61, 0.0, 0.0);
            scene.objects.push(sun);
            scene
        };
        let lit = renderer
            .render_to_image(&scene_with_shadow(false), 256, 256)
            .unwrap();
        let shadowed = renderer
            .render_to_image(&scene_with_shadow(true), 256, 256)
            .unwrap();
        let differing = lit
            .iter()
            .zip(shadowed.iter())
            .filter(|(a, b)| a != b)
            .count();
        eprintln!(
            "shadow on vs off: {differing} differing bytes of {}",
            256 * 256 * 4
        );
        assert!(
            differing > 200,
            "shadow map must visibly darken the ground, only {differing} bytes differ"
        );
        // The shadowed frame is darker overall in the shadow region:
        // the shadowed pixels are a subset of the lit frame, so the
        // total brightness must drop.
        let brightness = |px: &[u8]| -> u64 { px.iter().map(|b| *b as u64).sum() };
        assert!(
            brightness(&shadowed) < brightness(&lit),
            "shadowed frame must be darker than the unshadowed frame"
        );
    }

    #[test]
    fn lighting_tier_separates_hardware_support_from_active_rendering() {
        let renderer = Renderer::new().unwrap();
        // The hardware-facing API follows adapter features, but the
        // effective API reports only paths this renderer actually draws.
        let rt = renderer.rt_supported();
        eprintln!(
            "adapter: {} — rt_supported = {rt}",
            renderer.adapter_info().name
        );
        for mode in [
            engine_core::QualityMode::Auto,
            engine_core::QualityMode::Raster,
            engine_core::QualityMode::RayTraced,
            engine_core::QualityMode::FullPathTracing,
        ] {
            let mut scene = blank_scene();
            scene.lighting_quality = mode;
            assert_eq!(
                renderer.hardware_lighting_tier(&scene),
                engine_core::tier_for_quality(mode, rt),
                "hardware tier for {mode:?} must follow adapter support"
            );
            assert_eq!(
                renderer.effective_lighting_tier(&scene),
                engine_core::LightingTier::RasterPbr,
                "unimplemented RT mode {mode:?} must report the raster fallback"
            );
        }
    }

    #[test]
    fn frame_gen_resolves_on_this_adapter() {
        let renderer = Renderer::new().unwrap();
        // Capability: DLSS plumbing is complete on desktop
        // x86_64 (selectable), and FSR is proven on this VM's
        // lavapipe — the construction-time probe created every
        // chain pass (patched SPIR-V + Vulkan passthrough). The
        // vendor is lavapipe (not NVIDIA), so Auto resolves to
        // FSR here, not DLSS.
        let caps = renderer.frame_gen_capabilities();
        assert!(
            caps.fsr_supported,
            "FSR probe must pass on lavapipe: {:?}",
            renderer.fsr_support().unavailable_reasons
        );
        assert_eq!(
            caps.dlss_supported,
            cfg!(all(
                any(target_os = "windows", target_os = "linux"),
                target_arch = "x86_64"
            )),
            "DLSS is selectable exactly where NGX ships a driver core"
        );
        // The PURE resolver (no activation): forced DLSS resolves
        // because the capability says selectable; Auto resolves
        // to FSR on this non-NVIDIA adapter; forced FSR resolves.
        let mut scene = blank_scene();
        scene.frame_gen = engine_core::FrameGenMode::Dlss;
        assert_eq!(
            renderer.effective_frame_gen(&scene),
            Some(engine_core::FrameGenMode::Dlss),
            "forced DLSS resolves in the pure resolver"
        );
        scene.frame_gen = engine_core::FrameGenMode::Auto;
        assert_eq!(
            renderer.effective_frame_gen(&scene),
            Some(engine_core::FrameGenMode::Fsr),
            "Auto resolves to FSR on non-NVIDIA lavapipe"
        );
        scene.frame_gen = engine_core::FrameGenMode::Fsr;
        assert_eq!(
            renderer.effective_frame_gen(&scene),
            Some(engine_core::FrameGenMode::Fsr)
        );
        // The ACTIVATION-aware resolution: DLSS cannot activate
        // on lavapipe — a clear, step-naming error, fallback to
        // off, no panic, no session.
        assert!(!renderer.dlss_active());
        assert_eq!(renderer.dlss_error(), None);
        let mut scene = blank_scene();
        scene.frame_gen = engine_core::FrameGenMode::Dlss;
        let resolution = renderer.resolve_frame_gen(&scene, 128, 128);
        assert_eq!(resolution.requested, engine_core::FrameGenMode::Dlss);
        assert_eq!(resolution.effective, None, "lavapipe must fall back to off");
        let error = resolution
            .dlss_error
            .expect("activation must name its failure");
        assert!(
            error.contains("DLSS failed at"),
            "error must name the step: {error}"
        );
        assert!(
            error.contains("Frame generation is off"),
            "error must say frame generation is off: {error}"
        );
        assert!(!renderer.dlss_active(), "no session after a failed activation");
        assert_eq!(renderer.dlss_error(), Some(error.clone()));
        // The failure is sticky: a second resolve with the same
        // mode + size returns the recorded error without
        // re-attempting activation.
        let again = renderer.resolve_frame_gen(&scene, 128, 128);
        assert_eq!(again.effective, None);
        assert_eq!(again.dlss_error, Some(error));
        // Switching away clears the error; a different size
        // retries (and fails the same clean way on lavapipe).
        let mut off = blank_scene();
        off.frame_gen = engine_core::FrameGenMode::Off;
        let off_resolution = renderer.resolve_frame_gen(&off, 128, 128);
        assert_eq!(off_resolution.effective, None);
        assert_eq!(off_resolution.dlss_error, None);
        assert_eq!(renderer.dlss_error(), None);
        let retry = renderer.resolve_frame_gen(&scene, 64, 64);
        assert_eq!(retry.effective, None);
        assert!(
            retry.dlss_error.is_some(),
            "a new size retries activation and fails cleanly"
        );
    }
    #[test]
    fn adding_a_point_light_changes_rendered_pixels() {
        use engine_core::{GameObject, Light};
        let renderer = Renderer::new().unwrap();
        // Baseline: no scene lights -> default directional light.
        let mut plain = blank_scene();
        plain
            .objects
            .push(GameObject::sprite_2d("s1", "Hero", "sprites/hero.png"));
        let px_plain = renderer.render_to_image(&plain, 128, 128).unwrap();
        // Same scene + a bright red point light right in front of the sprite.
        let mut lit = plain.clone();
        let mut lamp = GameObject::light_object("l2", "Lamp", Light::point(3.0, 10.0));
        lamp.position = engine_core::Vec3::new(0.0, 0.0, 3.0);
        lamp.light.as_mut().unwrap().colour = [1.0, 0.0, 0.0];
        lit.objects.push(lamp);
        let px_lit = renderer.render_to_image(&lit, 128, 128).unwrap();
        let differing = px_plain
            .iter()
            .zip(px_lit.iter())
            .filter(|(a, b)| (**a as i32 - **b as i32).abs() > 4)
            .count();
        assert!(
            differing > 100,
            "point light must change the image, only {differing} bytes differ"
        );
        // And the lit pixels skew red.
        let red_px = px_lit
            .chunks_exact(4)
            .filter(|px| px[0] > 100 && px[0] as i32 - px[1] as i32 > 30)
            .count();
        assert!(
            red_px > 20,
            "red point light should tint pixels red, got {red_px}"
        );
    }

    #[test]
    fn overlay_rects_draw_on_top_of_scene() {
        let renderer = Renderer::new().unwrap();
        let scene = blank_scene();
        // A solid red rect over the centre; background stays elsewhere.
        let px = renderer
            .render_to_image_with_overlay(
                &scene,
                64,
                64,
                &[UiRect::new(16.0, 16.0, 32.0, 32.0, [1.0, 0.0, 0.0, 1.0])],
            )
            .unwrap();
        assert_eq!(px.len(), 64 * 64 * 4);
        let at = |x: usize, y: usize| -> [u8; 4] {
            let i = (y * 64 + x) * 4;
            [px[i], px[i + 1], px[i + 2], px[i + 3]]
        };
        let centre = at(32, 32);
        assert!(
            centre[0] > 200 && centre[1] < 50 && centre[2] < 50,
            "centre should be red from the overlay rect, got {centre:?}"
        );
        let bg = expected_background_bytes(scene.background);
        let corner = at(2, 2);
        assert!(
            (corner[0] as i32 - bg[0] as i32).abs() <= 4
                && (corner[1] as i32 - bg[1] as i32).abs() <= 4,
            "corner should stay background, got {corner:?} vs {bg:?}"
        );
    }

    #[test]
    fn emissive_object_glows_without_scene_lights() {
        use engine_core::{GameObject, Material, MaterialKind};
        let renderer = Renderer::new().unwrap();
        let mut scene = blank_scene();
        let mut orb = GameObject::model_3d("e1", "Orb", "models/orb.glb");
        orb.material = Material {
            kind: MaterialKind::Emissive,
            base_colour: [1.0, 0.0, 0.0],
            metallic: 0.0,
            roughness: 0.5,
            emissive_strength: 1.0,
        };
        scene.objects.push(orb);
        let px = renderer.render_to_image(&scene, 128, 128).unwrap();
        // Emissive red should appear even though the only light is the
        // default directional (which barely lights the front face).
        let bright_red = px
            .chunks_exact(4)
            .filter(|p| p[0] > 150 && p[1] < 80)
            .count();
        assert!(
            bright_red > 20,
            "emissive object should glow red, got {bright_red}"
        );
    }

    #[test]
    fn imported_mesh_geometry_is_rendered_instead_of_the_cube_placeholder() {
        let renderer = Renderer::new().unwrap();
        let asset = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../importers/tests/fixtures/goblin.glb");
        assert!(
            asset.is_file(),
            "the real imported-model fixture must exist"
        );
        let imported_model = importers::import_file(&asset).expect("import fixture model");
        let expected_local_bounds = imported_model_local_bounds(&imported_model)
            .expect("fixture model has finite indexed geometry");
        let mut imported_scene = blank_scene();
        imported_scene.objects.push(GameObject::model_3d(
            "mesh",
            "Goblin",
            asset.to_str().expect("fixture path is UTF-8"),
        ));
        let mut placeholder_scene = blank_scene();
        placeholder_scene.objects.push(GameObject::model_3d(
            "mesh",
            "Goblin",
            "models/no-such-placeholder.glb",
        ));
        let mut sun = GameObject::light_object("sun", "Sun", engine_core::Light::directional(1.5));
        sun.position = engine_core::Vec3::new(0.0, 5.0, 0.0);
        sun.rotation = engine_core::Vec3::new(-0.61, 0.0, 0.0);
        imported_scene.objects.push(sun.clone());
        placeholder_scene.objects.push(sun);

        let imported = renderer.render_to_image(&imported_scene, 192, 192).unwrap();
        let cached_bounds = renderer
            .mesh_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(asset.to_str().expect("fixture path is UTF-8"))
            .and_then(|cached| cached.mesh.local_bounds);
        assert_eq!(cached_bounds, Some(expected_local_bounds));
        assert!(
            renderer.last_draw_calls() >= 2,
            "an imported mesh must be drawn in both shadow and color passes"
        );
        let placeholder = renderer
            .render_to_image(&placeholder_scene, 192, 192)
            .unwrap();
        let differing_bytes = imported
            .iter()
            .zip(&placeholder)
            .filter(|(imported, placeholder)| imported != placeholder)
            .count();
        assert!(
            differing_bytes > 100,
            "an imported mesh must produce geometry-specific pixels, only {differing_bytes} bytes differ"
        );
        let background = expected_background_bytes(imported_scene.background);
        assert!(
            count_non_background_pixels(&imported, background, 4) > 100,
            "the imported model should be visible"
        );
    }

    #[test]
    fn gltf_base_color_factor_changes_rendered_primitive_color() {
        use engine_core::MaterialKind;

        let asset =
            std::env::temp_dir().join(format!("stanbeyond-pbr-factor-{}.glb", std::process::id()));
        std::fs::write(&asset, glb_with_red_base_color_factor()).unwrap();

        let renderer = Renderer::new().unwrap();
        let mut scene = blank_scene();
        let mut object = GameObject::model_3d(
            "pbr",
            "PBR triangle",
            asset.to_str().expect("temporary asset path is UTF-8"),
        );
        object.material.kind = MaterialKind::Unlit;
        scene.objects.push(object);
        let rendered = renderer.render_to_image(&scene, 192, 192);
        let _ = std::fs::remove_file(&asset);
        let pixels = rendered.unwrap();

        let red_pixels = pixels
            .chunks_exact(4)
            .filter(|pixel| pixel[0] > 200 && pixel[1] < 50 && pixel[2] < 50)
            .count();
        assert!(
            red_pixels > 20,
            "the imported red baseColorFactor should tint visible pixels, got {red_pixels}"
        );
    }

    fn write_texture_test_asset(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path =
            std::env::temp_dir().join(format!("stanbeyond-{name}-{}.glb", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn write_external_gltf_texture_test_asset(
        name: &str,
        image_bytes: &[u8],
    ) -> (std::path::PathBuf, std::path::PathBuf) {
        let directory =
            std::env::temp_dir().join(format!("stanbeyond-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let mut binary = Vec::new();
        for value in [-2.0f32, -2.0, 0.0, 2.0, -2.0, 0.0, 0.0, 2.0, 0.0] {
            binary.extend_from_slice(&value.to_le_bytes());
        }
        for _ in 0..3 {
            for value in [0.25f32, 0.5] {
                binary.extend_from_slice(&value.to_le_bytes());
            }
        }
        for index in [0u16, 1, 2] {
            binary.extend_from_slice(&index.to_le_bytes());
        }
        std::fs::write(directory.join("mesh.bin"), &binary).unwrap();
        std::fs::write(directory.join("texture.png"), image_bytes).unwrap();
        let document = serde_json::json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0}],
            "meshes": [{"primitives": [{
                "attributes": {"POSITION": 0, "TEXCOORD_0": 1},
                "indices": 2,
                "material": 0
            }]}],
            "materials": [{
                "pbrMetallicRoughness": {
                    "baseColorFactor": [1.0, 1.0, 1.0, 1.0],
                    "baseColorTexture": {"index": 0},
                    "metallicFactor": 0.0,
                    "roughnessFactor": 1.0
                }
            }],
            "textures": [{"sampler": 0, "source": 0}],
            "samplers": [{"magFilter": 9728, "minFilter": 9728, "wrapS": 33071, "wrapT": 33071}],
            "images": [{"uri": "texture.png"}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [-2.0, -2.0, 0.0], "max": [2.0, 2.0, 0.0]},
                {"bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC2"},
                {"bufferView": 2, "componentType": 5123, "count": 3, "type": "SCALAR"}
            ],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": 36},
                {"buffer": 0, "byteOffset": 36, "byteLength": 24},
                {"buffer": 0, "byteOffset": 60, "byteLength": 6}
            ],
            "buffers": [{"uri": "mesh.bin", "byteLength": binary.len()}]
        });
        let document_path = directory.join("model.gltf");
        std::fs::write(&document_path, serde_json::to_vec(&document).unwrap()).unwrap();
        (directory, document_path)
    }

    #[test]
    fn gltf_texture_sampling_uses_uvs_and_decodes_base_color_as_srgb() {
        use engine_core::MaterialKind;

        let uv_asset = write_texture_test_asset(
            "uv-sampling",
            &glb_with_base_color_texture(PNG_RED_BLUE_TWO_TEXELS, "OPAQUE", 0.5, [[0.75, 0.5]; 3]),
        );
        let red_asset = write_texture_test_asset(
            "uv-sampling-red",
            &glb_with_base_color_texture(PNG_RED_BLUE_TWO_TEXELS, "OPAQUE", 0.5, [[0.25, 0.5]; 3]),
        );
        let clamp_asset = write_texture_test_asset(
            "uv-sampling-clamp",
            &glb_with_base_color_texture(PNG_RED_BLUE_TWO_TEXELS, "OPAQUE", 0.5, [[1.25, 0.5]; 3]),
        );
        let gray_asset = write_texture_test_asset(
            "srgb-sampling",
            &glb_with_base_color_texture(PNG_GRAY_OPAQUE, "OPAQUE", 0.5, [[0.5, 0.5]; 3]),
        );
        let renderer = Renderer::new().unwrap();
        let mut uv_scene = blank_scene();
        uv_scene.background = [0.0, 0.0, 0.0];
        let mut uv_object = GameObject::model_3d("uv", "UV sample", uv_asset.to_str().unwrap());
        uv_object.material.kind = MaterialKind::Unlit;
        uv_scene.objects.push(uv_object);
        let uv_pixels = renderer.render_to_image(&uv_scene, 192, 192).unwrap();

        let mut red_scene = blank_scene();
        red_scene.background = [0.0, 0.0, 0.0];
        let mut red_object =
            GameObject::model_3d("red-uv", "red UV sample", red_asset.to_str().unwrap());
        red_object.material.kind = MaterialKind::Unlit;
        red_scene.objects.push(red_object);
        let red_pixels = renderer.render_to_image(&red_scene, 192, 192).unwrap();

        let mut clamp_scene = blank_scene();
        clamp_scene.background = [0.0, 0.0, 0.0];
        let mut clamp_object =
            GameObject::model_3d("clamp", "clamped UV sample", clamp_asset.to_str().unwrap());
        clamp_object.material.kind = MaterialKind::Unlit;
        clamp_scene.objects.push(clamp_object);
        let clamp_pixels = renderer.render_to_image(&clamp_scene, 192, 192).unwrap();

        let mut gray_scene = blank_scene();
        gray_scene.background = [0.0, 0.0, 0.0];
        let mut gray_object =
            GameObject::model_3d("gray", "sRGB sample", gray_asset.to_str().unwrap());
        gray_object.material.kind = MaterialKind::Unlit;
        gray_scene.objects.push(gray_object);
        let gray_pixels = renderer.render_to_image(&gray_scene, 192, 192).unwrap();
        let _ = std::fs::remove_file(uv_asset);
        let _ = std::fs::remove_file(red_asset);
        let _ = std::fs::remove_file(clamp_asset);
        let _ = std::fs::remove_file(gray_asset);

        let blue_pixels = uv_pixels
            .chunks_exact(4)
            .filter(|pixel| pixel[2] > 240 && pixel[0] < 20 && pixel[1] < 20)
            .count();
        assert!(
            blue_pixels > 20,
            "UV=0.75 should sample the second (blue) texel, found {blue_pixels} blue pixels"
        );
        let red_samples = red_pixels
            .chunks_exact(4)
            .filter(|pixel| pixel[0] > 240 && pixel[1] < 20 && pixel[2] < 20)
            .count();
        assert!(
            red_samples > 20,
            "UV=0.25 should sample the first (red) texel, found {red_samples} red pixels"
        );
        let clamped_blue = clamp_pixels
            .chunks_exact(4)
            .filter(|pixel| pixel[2] > 240 && pixel[0] < 20 && pixel[1] < 20)
            .count();
        assert!(
            clamped_blue > 20,
            "UV=1.25 should clamp to the second (blue) texel, found {clamped_blue} blue pixels"
        );
        let gray_samples = gray_pixels
            .chunks_exact(4)
            .filter(|pixel| {
                (120..=136).contains(&pixel[0])
                    && (120..=136).contains(&pixel[1])
                    && (120..=136).contains(&pixel[2])
            })
            .count();
        assert!(
            gray_samples > 20,
            "sRGB texture RGB should round-trip to approximately 128 output bytes, found {gray_samples}"
        );
    }

    fn render_metallic_roughness_asset(
        renderer: &Renderer,
        asset: &std::path::Path,
        light_position: engine_core::Vec3,
        camera_position: Option<engine_core::Vec3>,
    ) -> Vec<u8> {
        use engine_core::Light;

        let mut scene = blank_scene();
        scene.background = [0.0, 0.0, 0.0];
        let mut object = GameObject::model_3d("mr-object", "MR surface", asset.to_str().unwrap());
        object.material.metallic = 1.0;
        object.material.roughness = 1.0;
        scene.objects.push(object);
        // `Some` places a scene camera on the surface normal
        // (default rotation looks down -Z), so the view, light
        // and half-vector can all align with the normal; `None`
        // keeps the default camera.
        if let Some(position) = camera_position {
            let mut camera = GameObject::camera_object("mr-camera", "MR test camera");
            camera.position = position;
            scene.objects.push(camera);
            scene.active_camera_id = Some("mr-camera".to_string());
        }
        let mut point =
            GameObject::light_object("mr-light", "MR test light", Light::point(1.0, 0.0));
        point.position = light_position;
        scene.objects.push(point);
        renderer.render_to_image(&scene, 192, 192).unwrap()
    }

    fn rgb_sum(pixels: &[u8]) -> u64 {
        pixels
            .chunks_exact(4)
            .map(|pixel| u64::from(pixel[0]) + u64::from(pixel[1]) + u64::from(pixel[2]))
            .sum()
    }

    #[test]
    fn gltf_metallic_roughness_channels_affect_surface_response() {
        use engine_core::Vec3;
        let uv = [[0.5, 0.5]; 3];
        let paths = [
            write_texture_test_asset(
                "mr-roughness-low",
                &glb_with_metallic_roughness_texture(PNG_MR_GREEN_ZERO_BLUE_HALF, uv, 1.0, 1.0),
            ),
            write_texture_test_asset(
                "mr-roughness-high",
                &glb_with_metallic_roughness_texture(PNG_MR_GREEN_ONE_BLUE_HALF, uv, 1.0, 1.0),
            ),
            write_texture_test_asset(
                "mr-metallic-low",
                &glb_with_metallic_roughness_texture(PNG_MR_GREEN_HALF_BLUE_ZERO, uv, 1.0, 1.0),
            ),
            write_texture_test_asset(
                "mr-metallic-high",
                &glb_with_metallic_roughness_texture(PNG_MR_GREEN_HALF_BLUE_ONE, uv, 1.0, 1.0),
            ),
        ];
        let renderer = Renderer::new().unwrap();
        // Off-axis light (the historical setup): the specular
        // lobe is weak away from the reflection direction.
        let off_axis = Vec3::new(4.0, 0.0, 5.0);
        let rendered: Vec<_> = paths
            .iter()
            .map(|path| render_metallic_roughness_asset(&renderer, path, off_axis, None))
            .collect();
        // On-normal light and camera (both on the surface normal,
        // so light, view and half-vector align with it): the
        // specular lobe is at its peak and dominates the
        // dielectric's diffuse term.
        let on_normal = Vec3::new(0.0, 0.0, 9.0);
        let metallic_on_axis: Vec<_> = paths[2..]
            .iter()
            .map(|path| {
                render_metallic_roughness_asset(&renderer, path, on_normal, Some(on_normal))
            })
            .collect();
        for path in &paths {
            let _ = std::fs::remove_file(path);
        }

        assert!(
            rgb_sum(&rendered[0]) < rgb_sum(&rendered[1]),
            "green channel (roughness) should widen the highlight as it increases"
        );
        // Cook-Torrance is energy-conserving: a metal has no
        // diffuse term, so off-axis — where the broad specular
        // lobe is weak — the metal is DARKER than the dielectric,
        // even though its specular response is stronger. The
        // v0.1 assertion (metal always brighter) encoded the old
        // Lambert + Blinn-Phong model, which kept the full
        // diffuse term under the metallic specular.
        assert!(
            rgb_sum(&rendered[3]) < rgb_sum(&rendered[2]),
            "off-axis, the metal must be darker: Cook-Torrance removes its diffuse term"
        );
        assert!(
            rgb_sum(&metallic_on_axis[0]) < rgb_sum(&metallic_on_axis[1]),
            "on-normal, blue channel (metallic) should scale the specular response as it increases"
        );
    }

    #[test]
    fn gltf_metallic_roughness_texture_is_sampled_as_linear_data() {
        let uv = [[0.5, 0.5]; 3];
        let half = 128.0 / 255.0;
        let encoded_half = write_texture_test_asset(
            "mr-linear-half-texel",
            &glb_with_metallic_roughness_texture(PNG_GRAY_OPAQUE, uv, 1.0, 1.0),
        );
        let equivalent_factors = write_texture_test_asset(
            "mr-linear-factor-equivalent",
            &glb_with_metallic_roughness_texture(PNG_WHITE_TRANSPARENT, uv, half, half),
        );
        let renderer = Renderer::new().unwrap();
        let light = engine_core::Vec3::new(4.0, 0.0, 5.0);
        let encoded_pixels = render_metallic_roughness_asset(&renderer, &encoded_half, light, None);
        let factor_pixels =
            render_metallic_roughness_asset(&renderer, &equivalent_factors, light, None);
        let _ = std::fs::remove_file(encoded_half);
        let _ = std::fs::remove_file(equivalent_factors);

        assert_eq!(
            encoded_pixels, factor_pixels,
            "linear 128/255 texture channels should match full-white channels multiplied by 128/255 factors; alpha is not a metallic-roughness channel"
        );
    }

    #[test]
    fn gltf_metallic_roughness_texture_uses_its_selected_uv_set() {
        let left_uv1 = [[0.25, 0.5]; 3];
        let right_uv1 = [[0.75, 0.5]; 3];
        let left = write_texture_test_asset(
            "mr-uv-left",
            &glb_with_metallic_roughness_texture(PNG_RED_BLUE_TWO_TEXELS, left_uv1, 1.0, 1.0),
        );
        let right = write_texture_test_asset(
            "mr-uv-right",
            &glb_with_metallic_roughness_texture(PNG_RED_BLUE_TWO_TEXELS, right_uv1, 1.0, 1.0),
        );
        let renderer = Renderer::new().unwrap();
        let light = engine_core::Vec3::new(4.0, 0.0, 5.0);
        let left_pixels = render_metallic_roughness_asset(&renderer, &left, light, None);
        let right_pixels = render_metallic_roughness_asset(&renderer, &right, light, None);
        let _ = std::fs::remove_file(left);
        let _ = std::fs::remove_file(right);

        assert_ne!(
            left_pixels, right_pixels,
            "changing only TEXCOORD_1 must change the sampled metallic channel"
        );
    }

    fn render_normal_map_asset(renderer: &Renderer, asset: &std::path::Path) -> Vec<u8> {
        use engine_core::{Light, Vec3};

        let mut scene = blank_scene();
        scene.background = [0.0, 0.0, 0.0];
        let mut object = GameObject::model_3d(
            "normal-object",
            "Normal mapped surface",
            asset.to_str().unwrap(),
        );
        object.material.metallic = 0.0;
        object.material.roughness = 1.0;
        scene.objects.push(object);
        let mut point =
            GameObject::light_object("normal-light", "Normal test light", Light::point(1.0, 0.0));
        point.position = Vec3::new(8.0, 0.0, 3.0);
        scene.objects.push(point);
        renderer.render_to_image(&scene, 192, 192).unwrap()
    }

    #[test]
    fn gltf_normal_map_changes_pbr_pixels_and_respects_texture_scale() {
        let paths = [
            write_texture_test_asset(
                "normal-scale-zero",
                &glb_with_normal_texture(PNG_NORMAL_TILTED_X, 0.0),
            ),
            write_texture_test_asset(
                "normal-scale-half",
                &glb_with_normal_texture(PNG_NORMAL_TILTED_X, 0.5),
            ),
            write_texture_test_asset(
                "normal-scale-one",
                &glb_with_normal_texture(PNG_NORMAL_TILTED_X, 1.0),
            ),
        ];
        let renderer = Renderer::new().unwrap();
        let rendered: Vec<_> = paths
            .iter()
            .map(|path| render_normal_map_asset(&renderer, path))
            .collect();
        for path in &paths {
            let _ = std::fs::remove_file(path);
        }

        let zero_to_half = rendered[0]
            .iter()
            .zip(&rendered[1])
            .filter(|(zero, half)| (**zero).abs_diff(**half) > 1)
            .count();
        let half_to_one = rendered[1]
            .iter()
            .zip(&rendered[2])
            .filter(|(half, one)| (**half).abs_diff(**one) > 1)
            .count();
        assert!(
            zero_to_half > 100,
            "a nonzero normal texture scale should change rendered PBR pixels, found {zero_to_half} differing bytes"
        );
        assert!(
            half_to_one > 100,
            "normal texture scale should affect the sampled tangent-space normal, found {half_to_one} differing bytes"
        );
    }

    #[test]
    fn external_gltf_image_sidecar_changes_invalidate_the_gpu_mesh_cache() {
        use engine_core::MaterialKind;

        let (directory, document_path) =
            write_external_gltf_texture_test_asset("external-image-cache", PNG_RED_BLUE_TWO_TEXELS);
        let renderer = Renderer::new().unwrap();
        let mut scene = blank_scene();
        scene.background = [0.0, 0.0, 0.0];
        let mut object = GameObject::model_3d(
            "external-image",
            "External image",
            document_path.to_str().unwrap(),
        );
        object.material.kind = MaterialKind::Unlit;
        scene.objects.push(object);
        let original = renderer.render_to_image(&scene, 192, 192).unwrap();

        std::fs::write(directory.join("texture.png"), PNG_GRAY_OPAQUE).unwrap();
        let updated = renderer.render_to_image(&scene, 192, 192).unwrap();
        let _ = std::fs::remove_dir_all(&directory);

        let red_samples = original
            .chunks_exact(4)
            .filter(|pixel| pixel[0] > 240 && pixel[1] < 20 && pixel[2] < 20)
            .count();
        let gray_samples = updated
            .chunks_exact(4)
            .filter(|pixel| {
                (120..=136).contains(&pixel[0])
                    && (120..=136).contains(&pixel[1])
                    && (120..=136).contains(&pixel[2])
            })
            .count();
        assert!(red_samples > 20, "external PNG should initially render red");
        assert!(
            gray_samples > 20,
            "changing only the external image sidecar should reload gray pixels"
        );
    }

    #[test]
    fn gltf_alpha_mask_discards_transparent_texture_samples() {
        use engine_core::MaterialKind;

        let asset = write_texture_test_asset(
            "alpha-mask",
            &glb_with_base_color_texture(PNG_WHITE_TRANSPARENT, "MASK", 0.5, [[0.5, 0.5]; 3]),
        );
        let renderer = Renderer::new().unwrap();
        let blank_pixels = renderer.render_to_image(&blank_scene(), 192, 192).unwrap();
        let mut scene = blank_scene();
        let mut object = GameObject::model_3d("mask", "masked", asset.to_str().unwrap());
        object.material.kind = MaterialKind::Unlit;
        scene.objects.push(object);
        let rendered = renderer.render_to_image(&scene, 192, 192).unwrap();
        let _ = std::fs::remove_file(asset);
        assert_eq!(
            rendered, blank_pixels,
            "fully transparent MASK texels must discard"
        );
    }

    #[test]
    fn gltf_alpha_mask_discards_shadow_caster_texels() {
        use engine_core::{GameObject, Light, LightType, Vec3};

        let asset = write_texture_test_asset(
            "alpha-mask-shadow",
            &glb_with_base_color_texture(PNG_WHITE_TRANSPARENT, "MASK", 0.5, [[0.5, 0.5]; 3]),
        );
        let renderer = Renderer::new().unwrap();
        let make_scene = |include_masked_caster: bool| {
            let mut scene = blank_scene();
            let mut ground = GameObject::model_3d("shadow-ground", "Ground", "models/ground.glb");
            ground.scale = Vec3::new(10.0, 0.2, 10.0);
            scene.objects.push(ground);
            // Keep the shadow frustum identical in both renders. This
            // non-rendered camera proxy covers the test triangle's known
            // local extent, so the image comparison isolates alpha-mask
            // casting instead of comparing two differently fitted maps.
            let mut bounds_proxy = GameObject::camera_object("bounds-proxy", "Bounds proxy");
            bounds_proxy.position = Vec3::new(0.0, 1.5, 0.0);
            bounds_proxy.scale = Vec3::new(4.0, 4.0, 1.0);
            scene.objects.push(bounds_proxy);
            if include_masked_caster {
                let mut caster = GameObject::model_3d(
                    "masked-caster",
                    "Transparent masked caster",
                    asset.to_str().unwrap(),
                );
                caster.position = Vec3::new(0.0, 1.5, 0.0);
                scene.objects.push(caster);
            }
            let mut sun = GameObject::light_object(
                "shadow-sun",
                "Sun",
                Light {
                    light_type: LightType::Directional,
                    intensity: 1.5,
                    colour: [1.0, 1.0, 1.0],
                    shadows: true,
                    range: 0.0,
                    angle_deg: 0.0,
                },
            );
            sun.position = Vec3::new(0.0, 5.0, 0.0);
            sun.rotation = Vec3::new(-0.61, 0.0, 0.0);
            scene.objects.push(sun);
            scene
        };
        let without_caster = renderer
            .render_to_image(&make_scene(false), 256, 256)
            .unwrap();
        let with_masked_caster = renderer
            .render_to_image(&make_scene(true), 256, 256)
            .unwrap();
        let _ = std::fs::remove_file(asset);
        assert_eq!(
            with_masked_caster, without_caster,
            "fully transparent MASK texels must neither render nor cast shadows"
        );
    }

    #[test]
    fn gltf_alpha_blend_composites_texture_alpha_over_the_background() {
        use engine_core::MaterialKind;

        let asset = write_texture_test_asset(
            "alpha-blend",
            &glb_with_base_color_texture(PNG_WHITE_HALF_ALPHA, "BLEND", 0.5, [[0.5, 0.5]; 3]),
        );
        let renderer = Renderer::new().unwrap();
        let mut scene = blank_scene();
        scene.background = [0.0, 0.0, 1.0];
        let mut object = GameObject::model_3d("blend", "half red", asset.to_str().unwrap());
        object.material.kind = MaterialKind::Unlit;
        object.material.base_colour = [1.0, 0.0, 0.0];
        scene.objects.push(object);
        let pixels = renderer.render_to_image(&scene, 192, 192).unwrap();
        let _ = std::fs::remove_file(asset);
        let blended = pixels
            .chunks_exact(4)
            .filter(|pixel| pixel[0] > 160 && pixel[2] > 160 && pixel[1] < 20)
            .count();
        assert!(
            blended > 20,
            "half-alpha red over blue should create magenta pixels, found {blended}"
        );
    }

    #[test]
    fn transparent_mesh_draw_order_is_sorted_and_independent_of_scene_order() {
        use engine_core::MaterialKind;

        let asset = write_texture_test_asset(
            "blend-order",
            &glb_with_base_color_texture(PNG_WHITE_HALF_ALPHA, "BLEND", 0.5, [[0.5, 0.5]; 3]),
        );
        let renderer = Renderer::new().unwrap();
        let make_object = |id: &str, z: f32, colour: [f32; 3]| {
            let mut object = GameObject::model_3d(id, id, asset.to_str().unwrap());
            object.position.z = z;
            object.material.kind = MaterialKind::Unlit;
            object.material.base_colour = colour;
            object
        };
        let far_red = make_object("far-red", -1.0, [1.0, 0.0, 0.0]);
        let near_green = make_object("near-green", 1.0, [0.0, 1.0, 0.0]);
        let mut far_then_near = blank_scene();
        far_then_near.background = [0.0, 0.0, 1.0];
        far_then_near.objects = vec![far_red.clone(), near_green.clone()];
        let first = renderer.render_to_image(&far_then_near, 192, 192).unwrap();
        let mut near_then_far = far_then_near;
        near_then_far.objects.reverse();
        let second = renderer.render_to_image(&near_then_far, 192, 192).unwrap();
        let _ = std::fs::remove_file(asset);

        assert_eq!(
            first, second,
            "transparent output must not depend on input order"
        );
        let green_over_red = first
            .chunks_exact(4)
            .filter(|pixel| pixel[1] > 160 && pixel[0] > 100 && pixel[2] > 100)
            .count();
        assert!(
            green_over_red > 20,
            "the nearer green layer should composite over farther red and blue, found {green_over_red}"
        );
    }

    /// An Android window handle on a Linux host: the driver has no
    /// `VK_KHR_android_surface`, so surface creation must fail
    /// cleanly — never panic, never pretend a surface exists. The
    /// dangling pointer is never dereferenced: wgpu-hal checks for
    /// the extension first (see `create_surface_android`).
    fn android_mock_handles() -> (
        raw_window_handle::RawWindowHandle,
        raw_window_handle::RawDisplayHandle,
    ) {
        let window = raw_window_handle::RawWindowHandle::AndroidNdk(
            raw_window_handle::AndroidNdkWindowHandle::new(std::ptr::NonNull::dangling()),
        );
        let display = raw_window_handle::RawDisplayHandle::Android(
            raw_window_handle::AndroidDisplayHandle::new(),
        );
        (window, display)
    }

    #[test]
    fn surface_creation_from_unsupported_handle_reports_error_without_panicking() {
        let mut renderer = Renderer::new().unwrap();
        let (window, display) = android_mock_handles();
        let err = unsafe { renderer.create_presenter(window, display, 64, 64) }
            .expect_err("an Android handle on a Linux host must not yield a surface");
        let msg = format!("{err:#}");
        eprintln!("mock-handle surface creation failed as expected: {msg}");
        assert!(
            msg.contains("android_surface"),
            "error must name the missing support, got: {msg}"
        );
    }

    #[test]
    fn surface_creation_rejects_zero_size_before_touching_wgpu() {
        // `Surface::configure` panics on a zero dimension; the size
        // guard must fire first, before any surface is created.
        let mut renderer = Renderer::new().unwrap();
        let (window, display) = android_mock_handles();
        let err = unsafe { renderer.create_presenter(window, display, 0, 64) }
            .expect_err("zero-width surface creation must fail");
        assert!(
            format!("{err:#}").contains("width and height"),
            "error must name the size problem, got: {err:#}"
        );
    }

    /// A real X11 window (under Xvfb in VM runs) so the surface
    /// tests present for real instead of faking it. `None` when no
    /// X display is available — the surface tests then skip with a
    /// note instead of failing, so plain `cargo test` without X
    /// still passes. Run under `xvfb-run -a` for the real test.
    #[cfg(target_os = "linux")]
    struct X11Window {
        display: *mut x11::xlib::Display,
        window: x11::xlib::Window,
        screen: std::os::raw::c_int,
    }

    #[cfg(target_os = "linux")]
    impl X11Window {
        fn open(width: u32, height: u32) -> Option<Self> {
            if std::env::var_os("DISPLAY").is_none() {
                return None;
            }
            unsafe {
                let display = x11::xlib::XOpenDisplay(std::ptr::null());
                if display.is_null() {
                    return None;
                }
                let screen = x11::xlib::XDefaultScreen(display);
                let root = x11::xlib::XRootWindow(display, screen);
                let window =
                    x11::xlib::XCreateSimpleWindow(display, root, 0, 0, width, height, 0, 0, 0);
                if window == 0 {
                    x11::xlib::XCloseDisplay(display);
                    return None;
                }
                x11::xlib::XMapWindow(display, window);
                x11::xlib::XFlush(display);
                Some(Self {
                    display,
                    window,
                    screen,
                })
            }
        }

        fn raw_handles(
            &self,
        ) -> (
            raw_window_handle::RawWindowHandle,
            raw_window_handle::RawDisplayHandle,
        ) {
            let display_ptr =
                std::ptr::NonNull::new(self.display.cast()).expect("X display pointer");
            (
                raw_window_handle::RawWindowHandle::Xlib(raw_window_handle::XlibWindowHandle::new(
                    self.window,
                )),
                raw_window_handle::RawDisplayHandle::Xlib(
                    raw_window_handle::XlibDisplayHandle::new(Some(display_ptr), self.screen),
                ),
            )
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for X11Window {
        fn drop(&mut self) {
            unsafe {
                x11::xlib::XDestroyWindow(self.display, self.window);
                x11::xlib::XCloseDisplay(self.display);
            }
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn x11_surface_presents_and_counts_frames() {
        let Some(win) = X11Window::open(320, 240) else {
            eprintln!(
                "SKIP x11_surface_presents_and_counts_frames: no X display (run under xvfb-run -a for the real surface test)"
            );
            return;
        };
        let mut renderer = Renderer::new().unwrap();
        let (raw_window, raw_display) = win.raw_handles();
        let mut presenter = unsafe { renderer.create_presenter(raw_window, raw_display, 320, 240) }
            .expect("lavapipe must present to a real X11 window under Xvfb");
        eprintln!(
            "surface format: {:?}, size: {:?}",
            presenter.format(),
            presenter.size()
        );
        let scene = example_scene();
        assert_eq!(presenter.presents(), 0, "no frames presented yet");
        assert!(
            renderer
                .render_presented(&mut presenter, &scene, &[])
                .unwrap(),
            "first frame must present"
        );
        assert_eq!(
            presenter.presents(),
            1,
            "exactly one present per rendered frame"
        );
        assert!(
            renderer
                .render_presented(&mut presenter, &scene, &[])
                .unwrap(),
            "second frame must present"
        );
        assert_eq!(presenter.presents(), 2);
        let video_frame = VideoFrame {
            rgba: vec![255, 0, 0, 255],
            width: 1,
            height: 1,
            timestamp_secs: 0.0,
        };
        assert!(
            renderer
                .render_presented_with_video(&mut presenter, &scene, &[], &video_frame)
                .unwrap(),
            "video frame must present on the surface"
        );
        assert_eq!(presenter.presents(), 3);
        // The headless readback path is untouched by the surface:
        // the same renderer still renders offscreen pixels
        // afterwards, even when the surface format differs from the
        // headless format (its own pipeline set was built lazily).
        let px = renderer.render_to_image(&scene, 64, 64).unwrap();
        assert_eq!(px.len(), 64 * 64 * 4);
        let bg = expected_background_bytes(scene.background);
        assert!(
            count_non_background_pixels(&px, bg, 4) > 0,
            "headless render after presenting must still draw the scene"
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn x11_surface_resize_reconfigures() {
        let Some(win) = X11Window::open(320, 240) else {
            eprintln!(
                "SKIP x11_surface_resize_reconfigures: no X display (run under xvfb-run -a for the real surface test)"
            );
            return;
        };
        let mut renderer = Renderer::new().unwrap();
        let (raw_window, raw_display) = win.raw_handles();
        let mut presenter = unsafe { renderer.create_presenter(raw_window, raw_display, 320, 240) }
            .expect("lavapipe must present to a real X11 window under Xvfb");
        renderer
            .resize_presenter(&mut presenter, 640, 480)
            .expect("resize must reconfigure without error");
        assert_eq!(presenter.size(), (640, 480));
        assert!(
            renderer
                .render_presented(&mut presenter, &blank_scene(), &[])
                .unwrap(),
            "a frame after resize must present"
        );
        assert_eq!(presenter.presents(), 1);
        // A zero-size resize is rejected, not a configure panic, and
        // leaves the previous size in place.
        assert!(
            renderer.resize_presenter(&mut presenter, 0, 480).is_err(),
            "zero-width resize must fail"
        );
        assert_eq!(presenter.size(), (640, 480));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn x11_surface_loop_presents_once_per_frame() {
        // The Android render loop calls `render_presented` once per
        // frame it renders; simulate that loop here and count.
        let Some(win) = X11Window::open(320, 240) else {
            eprintln!(
                "SKIP x11_surface_loop_presents_once_per_frame: no X display (run under xvfb-run -a for the real surface test)"
            );
            return;
        };
        let mut renderer = Renderer::new().unwrap();
        let (raw_window, raw_display) = win.raw_handles();
        let mut presenter = unsafe { renderer.create_presenter(raw_window, raw_display, 320, 240) }
            .expect("lavapipe must present to a real X11 window under Xvfb");
        let scene = blank_scene();
        for i in 0..3 {
            assert!(
                renderer
                    .render_presented(&mut presenter, &scene, &[])
                    .unwrap(),
                "loop frame {i} must present"
            );
            assert_eq!(
                presenter.presents(),
                (i + 1) as u64,
                "present count must track rendered frames exactly"
            );
        }
    }

    /// Encode a tiny RGBA PNG in memory (2x2, all `pixel`).
    fn encode_test_png(pixel: [u8; 4]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(std::io::Cursor::new(&mut bytes), 2, 2);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        let data: Vec<u8> = (0..4).flat_map(|_| pixel).collect();
        writer.write_image_data(&data).unwrap();
        writer.finish().unwrap();
        bytes
    }

    /// Write `bytes` to a unique temp file; the caller removes it.
    fn write_temp_png(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "stanbeyond-spark-{name}-{}.png",
            std::process::id()
        ));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn png_decode_normalizes_to_rgba8() {
        let bytes = encode_test_png([255, 0, 0, 255]);
        let (width, height, rgba) = decode_png_rgba8(&bytes).unwrap();
        assert_eq!((width, height), (2, 2));
        assert_eq!(rgba, vec![255, 0, 0, 255].repeat(4));
        assert!(decode_png_rgba8(b"not a png").is_err());
        assert!(decode_png_rgba8(&bytes[..20]).is_err(), "truncated PNG");
    }

    #[test]
    fn sprite_renders_its_texture_pixels_not_the_hash_colour() {
        let renderer = Renderer::new().unwrap();
        let bytes = encode_test_png([255, 0, 0, 255]);
        let path = write_temp_png("sprite-red", &bytes);
        let mut scene = blank_scene();
        let mut sprite = GameObject::sprite_2d("s1", "Hero", path.to_str().unwrap());
        // Unlit + white base colour so the centre pixel is the
        // texel itself, not lighting or the hash colour.
        sprite.material.kind = engine_core::MaterialKind::Unlit;
        sprite.material.base_colour = [1.0, 1.0, 1.0];
        scene.objects.push(sprite);
        let pixels = renderer.render_to_image(&scene, 64, 64).unwrap();
        let centre = (32 * 64 + 32) * 4;
        assert_eq!(
            &pixels[centre..centre + 4],
            &[255, 0, 0, 255],
            "centre pixel must be the sprite's red texel"
        );
        // The hash colour for "Hero" is not pure red: the pixel
        // proves the texture path ran, not the fallback.
        let hash = object_colour("Hero", ObjectKind::Sprite2d);
        assert_ne!(
            [hash[0], hash[1], hash[2]],
            [1.0, 0.0, 0.0],
            "test would be vacuous if the hash colour were red"
        );
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn sprite_with_missing_asset_falls_back_to_the_hash_colour() {
        let renderer = Renderer::new().unwrap();
        let mut scene = blank_scene();
        let mut sprite = GameObject::sprite_2d("s1", "Hero", "sprites/does-not-exist.png");
        sprite.material.kind = engine_core::MaterialKind::Unlit;
        sprite.material.base_colour = [1.0, 1.0, 1.0];
        scene.objects.push(sprite);
        // Must render (not error) and must not be background:
        // the fallback quad is drawn.
        let pixels = renderer.render_to_image(&scene, 64, 64).unwrap();
        let bg = expected_background_bytes(scene.background);
        assert!(
            count_non_background_pixels(&pixels, bg, 4) > 0,
            "missing-asset sprite must still draw its fallback quad"
        );
    }

    #[test]
    fn device_creation_succeeds_on_llvmpipe_and_rt_flag_is_consistent() {
        // The RT feature is requested only when the adapter
        // reports it, so device creation must succeed on hardware
        // without RT (this VM's llvmpipe) — and rt_supported()
        // must agree with the hardware tier.
        let renderer = Renderer::new().unwrap();
        let scene = blank_scene();
        if renderer.rt_supported() {
            assert_eq!(
                renderer.hardware_lighting_tier(&scene),
                LightingTier::RayTracedShadowsReflections
            );
        } else {
            assert_eq!(
                renderer.hardware_lighting_tier(&scene),
                LightingTier::RasterPbr
            );
        }
        // No RT pipeline exists yet, so the rendered tier is
        // always raster regardless of the hardware flag.
        assert_eq!(
            renderer.effective_lighting_tier(&scene),
            LightingTier::RasterPbr
        );
    }

    #[test]
    fn renderer_reports_dlss_probe_status_for_this_adapter() {
        // Wiring check: the Renderer probes NGX once at
        // construction and surfaces it. On this VM (llvmpipe, no
        // NVIDIA GPU) the probe must be NoNvidiaGpu and the DLSS
        // dropdown entry must say an RTX GPU is needed — never a
        // claim that DLSS works. The entry is selectable (the
        // capability says the plumbing is complete); hardware
        // absence is an activation-time failure, not a gate.
        let renderer = Renderer::new().unwrap();
        assert_eq!(
            renderer.dlss_status(),
            dlss::DlssStatus::NoNvidiaGpu,
            "llvmpipe VM must probe NoNvidiaGpu"
        );
        assert!(!renderer.dlss_status().can_generate_frames());
        let dlss = renderer
            .frame_gen_options()
            .into_iter()
            .find(|o| o.mode == FrameGenMode::Dlss)
            .expect("DLSS option exists");
        assert_eq!(
            dlss.supported,
            cfg!(all(
                any(target_os = "windows", target_os = "linux"),
                target_arch = "x86_64"
            ))
        );
        assert_eq!(dlss.label, "NVIDIA DLSS Frame Gen");
        assert!(
            dlss.note.contains("RTX"),
            "DLSS note must name the RTX requirement: {}",
            dlss.note
        );
        assert!(
            dlss.note.contains("falls back to Off"),
            "DLSS note must name the activation fallback: {}",
            dlss.note
        );
    }

    #[test]
    fn renderer_options_label_fsr_and_rt_modes_unsupported_dlss_selectable() {
        let renderer = Renderer::new().unwrap();
        let caps = renderer.frame_gen_capabilities();
        let frame_gen = renderer.frame_gen_options();
        assert_eq!(frame_gen.len(), 4);
        for option in &frame_gen {
            match option.mode {
                FrameGenMode::Off | FrameGenMode::Auto => assert!(option.supported),
                // FSR follows the construction-time pipeline probe
                // (`caps.fsr_supported`): supported exactly when
                // the full chain loaded on this adapter, with a
                // plain label then and an "unsupported" label
                // otherwise. DLSS is selectable wherever the
                // capability says the plumbing is complete — its
                // label is plain, never "unsupported".
                FrameGenMode::Fsr => {
                    assert_eq!(
                        option.supported, caps.fsr_supported,
                        "FSR support must follow the capability probe"
                    );
                    if caps.fsr_supported {
                        assert_eq!(option.label, "AMD FSR Frame Gen");
                    } else {
                        assert!(option.label.contains("unsupported"));
                    }
                }
                FrameGenMode::Dlss => {
                    assert_eq!(
                        option.supported,
                        cfg!(all(
                            any(target_os = "windows", target_os = "linux"),
                            target_arch = "x86_64"
                        ))
                    );
                    assert_eq!(option.label, "NVIDIA DLSS Frame Gen");
                }
            }
        }
        let quality = renderer.quality_options();
        assert_eq!(quality.len(), 4);
        for option in &quality {
            match option.mode {
                QualityMode::Auto | QualityMode::Raster => assert!(option.supported),
                QualityMode::RayTraced | QualityMode::FullPathTracing => {
                    assert!(
                        !option.supported,
                        "mode {:?} must be unsupported",
                        option.mode
                    );
                    assert!(option.label.contains("unsupported"));
                }
            }
        }
    }

    #[test]
    fn generic_interpolation_gpu_matches_the_cpu_reference() {
        let renderer = Renderer::new().unwrap();
        assert!(renderer.generic_interpolation_supported());
        let prev = vec![0u8; 4 * 4 * 4];
        let curr = vec![255u8; 4 * 4 * 4];
        let at_zero = renderer
            .interpolate_frames_gpu(&prev, &curr, 4, 4, 0.0)
            .unwrap();
        assert_eq!(at_zero, prev, "alpha 0 returns the previous frame");
        let at_one = renderer
            .interpolate_frames_gpu(&prev, &curr, 4, 4, 1.0)
            .unwrap();
        assert_eq!(at_one, curr, "alpha 1 returns the current frame");
        let mid = renderer
            .interpolate_frames_gpu(&prev, &curr, 4, 4, 0.5)
            .unwrap();
        assert!(
            mid.iter().all(|&b| (127..=128).contains(&b)),
            "alpha 0.5 must be the midpoint, got {:?}",
            &mid[..4]
        );
        assert!(renderer
            .interpolate_frames_gpu(&prev, &curr[..8], 4, 4, 0.5)
            .is_err());
    }

    #[test]
    fn fsr3_all_vendored_shaders_load_as_wgpu_modules() {
        // The vendored set partitions exactly: the 19 passes in
        // FSR3_WGPU_LOADABLE_PASSES must each create a wgpu shader
        // module on the headless device (this proves the real AMD
        // shaders survive naga's SPIR-V frontend, not just DXC —
        // the 19th is the setup pass, which loads only because
        // the device requests MEMORY_DECORATION_COHERENT), and
        // the 18 in FSR3_WGPU_REJECTED_PASSES must each FAIL to
        // create one — `create_shader_module` panics on invalid
        // SPIR-V, so each pass is created under `catch_unwind`.
        // Every pass in FSR3_PASSES must appear in exactly one of
        // the two lists, so a future naga/wgpu that accepts more
        // shaders fails this test loudly instead of silently
        // changing what is wired. On top of that, every rejected
        // pass must load through exactly one of the two escape
        // routes — the 8 patched passes through naga, the 11
        // passthrough passes through raw SPIR-V — so all 37
        // passes are loadable on a feature-enabled Vulkan device.
        let renderer = Renderer::new().unwrap();
        let mut loadable: Vec<&str> = frame_gen::FSR3_WGPU_LOADABLE_PASSES.to_vec();
        let mut rejected: Vec<&str> = frame_gen::FSR3_WGPU_REJECTED_PASSES
            .iter()
            .map(|(n, _)| *n)
            .collect();
        loadable.sort_unstable();
        rejected.sort_unstable();
        let mut all: Vec<&str> = frame_gen::FSR3_PASSES
            .iter()
            .map(|(n, _)| *n)
            .collect();
        all.sort_unstable();
        let mut partitioned = loadable.clone();
        partitioned.extend(rejected.iter().copied());
        partitioned.sort_unstable();
        assert_eq!(
            partitioned, all,
            "loadable + rejected must partition all 37 vendored passes exactly"
        );
        assert_eq!(loadable.len(), 19, "19 passes load through naga on a feature-enabled device");
        assert_eq!(rejected.len(), 18, "18 passes are rejected by naga");
        let loads = |name: &str| -> bool {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                frame_gen::fsr3_shader_module(&renderer.device, name)
            }))
            .map(|m| m.is_some())
            .unwrap_or(false)
        };
        let loads_patched = |name: &str| -> bool {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                frame_gen::fsr3_patched_shader_module(&renderer.device, name)
            }))
            .map(|m| m.is_some())
            .unwrap_or(false)
        };
        let loads_passthrough = |name: &str| -> bool {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                frame_gen::fsr3_passthrough_shader_module(&renderer.device, name)
            }))
            .map(|m| m.is_some())
            .unwrap_or(false)
        };
        let mut failures = Vec::new();
        for name in frame_gen::FSR3_WGPU_LOADABLE_PASSES {
            if !loads(name) {
                failures.push(format!("{name}: should load but did not"));
            }
        }
        for (name, reason) in frame_gen::FSR3_WGPU_REJECTED_PASSES {
            if loads(name) {
                failures.push(format!(
                    "{name}: should be rejected by naga ({reason}) but now loads — update the lists"
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "FSR 3 SPIR-V / wgpu partition mismatch:\n{}",
            failures.join("\n")
        );
        // The escape routes: every rejected pass loads through
        // exactly one of them, and no loadable pass claims one.
        let mut route_failures = Vec::new();
        for name in frame_gen::FSR3_PATCHED_PASSES {
            if !loads_patched(name) {
                route_failures.push(format!("{name}: patched copy should load but did not"));
            }
            if loads_passthrough(name) {
                route_failures.push(format!("{name}: patched pass must not also be passthrough"));
            }
        }
        for name in frame_gen::FSR3_PASSTHROUGH_PASSES {
            if !loads_passthrough(name) {
                route_failures.push(format!("{name}: passthrough should load but did not"));
            }
            if loads_patched(name) {
                route_failures.push(format!("{name}: passthrough pass must not also be patched"));
            }
        }
        for (name, _) in frame_gen::FSR3_WGPU_REJECTED_PASSES {
            let patched = frame_gen::FSR3_PATCHED_PASSES.contains(name);
            let passthrough = frame_gen::FSR3_PASSTHROUGH_PASSES.contains(name);
            if patched == passthrough {
                route_failures.push(format!(
                    "{name}: rejected pass must be covered by exactly one escape route"
                ));
            }
        }
        assert!(
            route_failures.is_empty(),
            "FSR 3 patch/passthrough coverage mismatch:\n{}",
            route_failures.join("\n")
        );
    }

    #[test]
    fn fsr_optical_flow_prepare_luma_matches_rec709() {
        // The real AMD prepare-luma pass (not the generic blend):
        // per-pixel luma must be trunc(Rec709 * 255) of the input
        // colour, within ±1 for float rounding.
        let renderer = Renderer::new().unwrap();
        let (w, h) = (32u32, 32u32);
        let mut frame = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                let (r, g, b) = match (x >= 16, y >= 16) {
                    (false, false) => (0, 0, 0),
                    (true, false) => (255, 255, 255),
                    (false, true) => (255, 0, 0),
                    (true, true) => (0, 255, 0),
                };
                frame[i] = r;
                frame[i + 1] = g;
                frame[i + 2] = b;
                frame[i + 3] = 255;
            }
        }
        let luma = renderer
            .fsr_optical_flow_prepare_luma(&frame, w, h)
            .unwrap();
        assert_eq!(luma.len(), (w * h) as usize);
        let expect = |r: u8, g: u8, b: u8| -> u32 {
            let f = 0.2126 * (r as f32 / 255.0)
                + 0.7152 * (g as f32 / 255.0)
                + 0.0722 * (b as f32 / 255.0);
            (f * 255.0) as u32 // trunc, like the shader's uint cast
        };
        let check = |luma: &[u32], x: u32, y: u32, r: u8, g: u8, b: u8| {
            let got = luma[(y * w + x) as usize];
            let want = expect(r, g, b);
            assert!(
                (got as i64 - want as i64).abs() <= 1,
                "pixel ({x},{y}): got {got}, want {want}"
            );
        };
        check(&luma, 0, 0, 0, 0, 0);
        check(&luma, 15, 15, 0, 0, 0);
        check(&luma, 16, 0, 255, 255, 255);
        check(&luma, 31, 15, 255, 255, 255);
        check(&luma, 0, 16, 255, 0, 0);
        check(&luma, 15, 31, 255, 0, 0);
        check(&luma, 16, 16, 0, 255, 0);
        check(&luma, 31, 31, 0, 255, 0);
        // Pure blue, whole frame: 0.0722 * 255 = 18.
        let blue = vec![0u8, 0, 255, 255]
            .into_iter()
            .cycle()
            .take((w * h * 4) as usize)
            .collect::<Vec<u8>>();
        let blue_luma = renderer
            .fsr_optical_flow_prepare_luma(&blue, w, h)
            .unwrap();
        assert!(
            blue_luma.iter().all(|&v| (17..=19).contains(&v)),
            "pure blue luma must be ~18, got {:?}",
            &blue_luma[..4]
        );
        // Error paths, never silent truncation.
        assert!(renderer
            .fsr_optical_flow_prepare_luma(&frame[..8], w, h)
            .is_err());
        assert!(renderer
            .fsr_optical_flow_prepare_luma(&[], 0, 0)
            .is_err());
    }

    #[test]
    fn point_light_shadow_map_renders_and_adds_shadow_passes() {
        use engine_core::Light;
        let renderer = Renderer::new().unwrap();
        let mut plain = blank_scene();
        plain
            .objects
            .push(GameObject::sprite_2d("s1", "Hero", "sprites/hero.png"));
        let plain_calls = {
            renderer.render_to_image(&plain, 64, 64).unwrap();
            renderer.last_draw_calls()
        };
        let mut lit = blank_scene();
        lit.objects
            .push(GameObject::sprite_2d("s1", "Hero", "sprites/hero.png"));
        let mut lamp = GameObject::light_object("l1", "Lamp", Light::point(2.0, 10.0));
        lamp.position = engine_core::Vec3::new(2.0, 2.0, 3.0);
        lamp.light.as_mut().unwrap().shadows = true;
        lit.objects.push(lamp);
        let pixels = renderer.render_to_image(&lit, 64, 64).unwrap();
        assert_eq!(pixels.len(), 64 * 64 * 4);
        // The omni cube pass renders the scene into 6 faces, so
        // the shadowed scene records strictly more draws than
        // the same scene without the shadow-casting light.
        assert!(
            renderer.last_draw_calls() > plain_calls,
            "omni shadow pass must add draws ({} vs {plain_calls})",
            renderer.last_draw_calls()
        );
    }

    #[test]
    fn light_gizmo_draws_at_the_light_position() {
        use engine_core::Light;
        let renderer = Renderer::new().unwrap();
        let mut scene = blank_scene();
        // A red point light at the origin: its gizmo cube sits
        // at the centre of the default view.
        let mut lamp = GameObject::light_object("l1", "Lamp", Light::point(1.0, 5.0));
        lamp.position = engine_core::Vec3::new(0.0, 0.5, 0.0);
        lamp.light.as_mut().unwrap().colour = [1.0, 0.0, 0.0];
        scene.objects.push(lamp);
        let pixels = renderer.render_to_image(&scene, 64, 64).unwrap();
        let centre = (32 * 64 + 32) * 4;
        assert_eq!(
            &pixels[centre..centre + 4],
            &[255, 0, 0, 255],
            "centre pixel must be the red light gizmo"
        );
    }

    // --- Frame-gen inputs: texture readback helpers + tests ---
    //
    // The velocity/depth/hudless textures are GPU-side, so these
    // tests read them back through a staging buffer. 64x64 is
    // used everywhere: at 4 bytes/pixel the row is 256 bytes,
    // already aligned to COPY_BYTES_PER_ROW_ALIGNMENT, so no
    // padding stripping is needed.

    fn f16_to_f32(bits: u16) -> f32 {
        let sign = ((bits >> 15) & 1) as u32;
        let exp = ((bits >> 10) & 0x1f) as u32;
        let mant = (bits & 0x3ff) as u32;
        let f32_bits = if exp == 0 {
            // Zero, or a subnormal (< 6e-5 px) — zero for the
            // purposes of these tests.
            sign << 31
        } else if exp == 31 {
            (sign << 31) | (0xff << 23) | (mant << 13)
        } else {
            (sign << 31) | ((exp + 112) << 23) | (mant << 13)
        };
        f32::from_bits(f32_bits)
    }

    fn read_texture_bytes(
        renderer: &Renderer,
        texture: &wgpu::Texture,
        width: u32,
        height: u32,
        bytes_per_pixel: u32,
    ) -> Vec<u8> {
        let bytes_per_row = width * bytes_per_pixel;
        let padded_row = bytes_per_row
            .div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let staging = renderer.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("frame-gen-test-readback"),
            size: (padded_row * height) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder =
            renderer
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("frame-gen-test-readback-encoder"),
                });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        renderer.queue.submit([encoder.finish()]);
        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
        renderer
            .device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        rx.recv().unwrap().unwrap();
        let mut data = Vec::with_capacity((bytes_per_row * height) as usize);
        {
            let mapped = slice.get_mapped_range().unwrap();
            for y in 0..height as usize {
                let start = y * padded_row as usize;
                data.extend_from_slice(&mapped[start..start + bytes_per_row as usize]);
            }
        }
        staging.unmap();
        data
    }

    fn velocity_pixels(renderer: &Renderer, inputs: &FrameGenInputs) -> Vec<[f32; 2]> {
        let bytes = read_texture_bytes(
            renderer,
            &inputs.velocity,
            inputs.width,
            inputs.height,
            4,
        );
        bytes
            .chunks_exact(4)
            .map(|c| {
                [
                    f16_to_f32(u16::from_le_bytes([c[0], c[1]])),
                    f16_to_f32(u16::from_le_bytes([c[2], c[3]])),
                ]
            })
            .collect()
    }

    fn depth_values(
        renderer: &Renderer,
        texture: &wgpu::Texture,
        width: u32,
        height: u32,
    ) -> Vec<f32> {
        let bytes = read_texture_bytes(renderer, texture, width, height, 4);
        bytes
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect()
    }

    fn box_scene() -> Scene {
        let mut scene = blank_scene();
        let mut cube = GameObject::model_3d("b1", "Crate", "models/crate.glb");
        cube.kind = ObjectKind::Box3d;
        cube.scale = engine_core::Vec3::new(2.0, 2.0, 2.0);
        scene.objects.push(cube);
        scene
    }

    fn render_camera_at(x: f32) -> RenderCamera {
        RenderCamera {
            position: [x, 0.0, 5.0],
            target: [0.0, 0.0, 0.0],
            up: [0.0, 1.0, 0.0],
            vertical_fov_degrees: 55.0,
            near_plane: 0.1,
            far_plane: 100.0,
        }
    }

    /// The view-projection a 64x64 render uses for a `RenderCamera`
    /// (aspect 1.0).
    fn render_view_proj(camera: &RenderCamera) -> Mat4 {
        SceneRenderCamera::from(*camera)
            .view_projection(1.0)
            .expect("a valid camera builds a view-projection")
    }

    fn ortho_camera_at(x: f32) -> SceneRenderCamera {
        SceneRenderCamera {
            position: [x, 0.0, 5.0],
            target: [x, 0.0, 0.0],
            up: [0.0, 1.0, 0.0],
            projection: SceneProjection::Orthographic {
                vertical_height: 4.0,
            },
            near_plane: 0.1,
            far_plane: 100.0,
        }
    }

    /// Transform a world point to clip space with a column-major
    /// `Mat4` (the renderer's math has no Vec4 type — plain
    /// arrays, `m[col * 4 + row]`).
    fn transform_clip(view_proj: Mat4, point: [f32; 3]) -> [f32; 4] {
        let m = &view_proj.0;
        [
            m[0] * point[0] + m[4] * point[1] + m[8] * point[2] + m[12],
            m[1] * point[0] + m[5] * point[1] + m[9] * point[2] + m[13],
            m[2] * point[0] + m[6] * point[1] + m[10] * point[2] + m[14],
            m[3] * point[0] + m[7] * point[1] + m[11] * point[2] + m[15],
        ]
    }

    /// Project a world point through a view-projection to NDC.
    fn project_ndc(view_proj: Mat4, point: [f32; 3]) -> [f32; 3] {
        let clip = transform_clip(view_proj, point);
        [
            clip[0] / clip[3],
            clip[1] / clip[3],
            clip[2] / clip[3],
        ]
    }

    #[test]
    fn frame_gen_static_scene_velocity_is_zero_and_depth_is_sane() {
        let renderer = Renderer::new().unwrap();
        let scene = box_scene();
        let camera = render_camera_at(0.0);
        renderer
            .render_to_image_with_camera(&scene, 64, 64, &camera)
            .unwrap();
        let first = renderer.frame_gen_inputs().expect("inputs after a render");
        assert_eq!(
            first.frame_time_seconds,
            1.0 / 60.0,
            "first frame has no measurement yet, so it falls back to 1/60 s"
        );
        let pixels = renderer
            .render_to_image_with_camera(&scene, 64, 64, &camera)
            .unwrap();
        let inputs = renderer.frame_gen_inputs().expect("inputs after a render");
        assert_eq!(inputs.width, 64);
        assert_eq!(inputs.height, 64);
        assert_eq!(inputs.frame_index, 1, "second render is frame 1");
        assert_eq!(inputs.colour_format, wgpu::TextureFormat::Rgba8UnormSrgb);
        let velocity = velocity_pixels(&renderer, &inputs);
        let max_speed = velocity
            .iter()
            .map(|v| v[0].abs().max(v[1].abs()))
            .fold(0.0f32, f32::max);
        assert!(
            max_speed < 1e-3,
            "static scene + static camera must be ~zero velocity, max was {max_speed}"
        );
        let depths = depth_values(&renderer, &inputs.depth_current, 64, 64);
        let centre = depths[32 * 64 + 32];
        let corner = depths[0];
        assert!(centre < 1.0, "centre pixel is on the box, depth {centre}");
        assert_eq!(corner, 1.0, "background corner is at the far plane");
        let expected = project_ndc(render_view_proj(&camera), [0.0, 0.0, 1.0]);
        assert!(
            (centre - expected[2]).abs() < 1e-3,
            "centre depth {centre} must match analytic NDC z {}",
            expected[2]
        );
        // The rendered image itself is the box on the background.
        assert_eq!(pixels.len(), 64 * 64 * 4);
    }

    #[test]
    fn frame_gen_ortho_camera_translation_velocity_is_constant() {
        let renderer = Renderer::new().unwrap();
        let scene = box_scene();
        // Orthographic camera, vertical height 4 over 64 px: 16 px
        // per world unit. Translating the camera +1 in X (target
        // follows, so this is a pure translation) moves the box
        // centre to x=16; sample there, on the box, not at the now-
        // background screen centre. The vector must be (+16, 0) px.
        renderer
            .render_to_image_internal(
                &scene, 64, 64, &[], &[], &[], None, None, &ortho_camera_at(0.0),
            )
            .unwrap();
        renderer
            .render_to_image_internal(
                &scene, 64, 64, &[], &[], &[], None, None, &ortho_camera_at(1.0),
            )
            .unwrap();
        let inputs = renderer.frame_gen_inputs().expect("inputs after a render");
        let velocity = velocity_pixels(&renderer, &inputs);
        let object_centre = velocity[32 * 64 + 16];
        assert!(
            (object_centre[0] - 16.0).abs() < 0.5 && object_centre[1].abs() < 0.5,
            "on-object velocity must be (16, 0) px, was {object_centre:?}"
        );
        let corner = velocity[0];
        assert!(
            corner[0].abs() < 1e-3 && corner[1].abs() < 1e-3,
            "background velocity must be zero, was {corner:?}"
        );
        // The same number from the pure CPU helper: clip
        // positions of the front-face centre through both
        // orthographic view-projections.
        let mv = frame_gen::motion_vector_pixels(
            transform_clip(ortho_camera_at(1.0).view_projection(1.0).unwrap(), [0.0, 0.0, 1.0]),
            transform_clip(ortho_camera_at(0.0).view_projection(1.0).unwrap(), [0.0, 0.0, 1.0]),
            64.0,
            64.0,
        );
        assert_eq!(mv, [16.0, 0.0]);
    }

    #[test]
    fn frame_gen_perspective_camera_translation_velocity_is_analytic() {
        let renderer = Renderer::new().unwrap();
        let scene = box_scene();
        let camera0 = render_camera_at(0.0);
        let camera1 = render_camera_at(0.5);
        renderer
            .render_to_image_with_camera(&scene, 64, 64, &camera0)
            .unwrap();
        renderer
            .render_to_image_with_camera(&scene, 64, 64, &camera1)
            .unwrap();
        let inputs = renderer.frame_gen_inputs().expect("inputs after a render");
        let velocity = velocity_pixels(&renderer, &inputs);
        // The front-face centre (0, 0, 1) projected through both
        // view-projections gives the analytic motion vector.
        let prev = project_ndc(render_view_proj(&camera0), [0.0, 0.0, 1.0]);
        let curr = project_ndc(render_view_proj(&camera1), [0.0, 0.0, 1.0]);
        let expected = [
            (prev[0] - curr[0]) * 0.5 * 64.0,
            (curr[1] - prev[1]) * 0.5 * 64.0,
        ];
        let px = ((curr[0] + 1.0) * 0.5 * 64.0).round() as usize;
        let py = ((1.0 - curr[1]) * 0.5 * 64.0).round() as usize;
        let sampled = velocity[py * 64 + px];
        assert!(
            (sampled[0] - expected[0]).abs() < 1.5
                && (sampled[1] - expected[1]).abs() < 1.5,
            "sampled velocity {sampled:?} at ({px}, {py}) must match analytic {expected:?}"
        );
        assert!(
            sampled[0].abs() + sampled[1].abs() > 1.0,
            "the velocity must be non-vacuous, was {sampled:?}"
        );
    }

    #[test]
    fn frame_gen_object_motion_velocity_is_nonzero_on_the_object() {
        let renderer = Renderer::new().unwrap();
        let camera = render_camera_at(0.0);
        let mut scene = box_scene();
        renderer
            .render_to_image_with_camera(&scene, 64, 64, &camera)
            .unwrap();
        // Move the box +0.5 in X; the centre pixel stays on its
        // front face, and its velocity must point left (prev -
        // current is negative when the surface moves right).
        scene.objects[0].position.x = 0.5;
        renderer
            .render_to_image_with_camera(&scene, 64, 64, &camera)
            .unwrap();
        let inputs = renderer.frame_gen_inputs().expect("inputs after a render");
        let velocity = velocity_pixels(&renderer, &inputs);
        let centre = velocity[32 * 64 + 32];
        assert!(
            centre[0] < -5.0 && centre[1].abs() < 1.0,
            "centre velocity must point left and be large, was {centre:?}"
        );
        let corner = velocity[0];
        assert!(
            corner[0].abs() < 1e-3 && corner[1].abs() < 1e-3,
            "background velocity must stay zero, was {corner:?}"
        );
    }

    #[test]
    fn frame_gen_depth_current_and_previous_track_the_scene() {
        let renderer = Renderer::new().unwrap();
        let camera = render_camera_at(0.0);
        let mut scene = box_scene();
        renderer
            .render_to_image_with_camera(&scene, 64, 64, &camera)
            .unwrap();
        let first = renderer.frame_gen_inputs().expect("inputs after first render");
        let first_depths = depth_values(&renderer, &first.depth_current, 64, 64);
        let first_centre = first_depths[32 * 64 + 32];
        // Move the box away from the camera (the camera is at
        // z = 5 looking down -z, so away is -z): its front face
        // goes from z = 1 to z = 0.5, so depth grows, and the new
        // previous depth must equal the old current depth.
        scene.objects[0].position.z = -0.5;
        renderer
            .render_to_image_with_camera(&scene, 64, 64, &camera)
            .unwrap();
        let second = renderer
            .frame_gen_inputs()
            .expect("inputs after second render");
        let second_depths = depth_values(&renderer, &second.depth_current, 64, 64);
        let second_centre = second_depths[32 * 64 + 32];
        assert!(
            second_centre > first_centre,
            "farther box must be deeper: {first_centre} -> {second_centre}"
        );
        let expected = project_ndc(render_view_proj(&camera), [0.0, 0.0, 0.5]);
        assert!(
            (second_centre - expected[2]).abs() < 1e-3,
            "second centre depth {second_centre} must match analytic {}",
            expected[2]
        );
        let prev_depths = depth_values(&renderer, &second.depth_previous, 64, 64);
        assert!(
            (prev_depths[32 * 64 + 32] - first_centre).abs() < 1e-6,
            "previous depth must be the first frame's current depth"
        );
        assert_eq!(
            prev_depths[0], 1.0,
            "previous depth background stays at the far plane"
        );
    }

    #[test]
    fn frame_gen_hudless_colour_excludes_overlay() {
        let renderer = Renderer::new().unwrap();
        let scene = box_scene();
        let rects = vec![UiRect::new(16.0, 16.0, 32.0, 32.0, [1.0, 0.0, 0.0, 1.0])];
        let pixels = renderer
            .render_to_image_with_overlay(&scene, 64, 64, &rects)
            .unwrap();
        let centre = 32 * 64 * 4 + 32 * 4;
        assert!(
            pixels[centre] > 200 && pixels[centre + 1] < 50 && pixels[centre + 2] < 50,
            "the presented frame must show the red HUD rect, got {:?}",
            &pixels[centre..centre + 4]
        );
        let inputs = renderer.frame_gen_inputs().expect("inputs after a render");
        let hudless = read_texture_bytes(&renderer, &inputs.hudless_colour, 64, 64, 4);
        // The centre pixel is on the box, not the background — so
        // the HUD-less centre must equal the same pixel of a
        // render of the same scene with no overlay (same default
        // camera), not the background colour.
        let plain = renderer.render_to_image(&scene, 64, 64).unwrap();
        assert_eq!(
            &hudless[centre..centre + 4],
            &plain[centre..centre + 4],
            "the HUD-less texture must show the scene (box), not the HUD"
        );
        assert!(
            hudless[centre] < 200 || hudless[centre + 1] > 50,
            "the HUD-less centre must not be the red rect, got {:?}",
            &hudless[centre..centre + 4]
        );
        // A background pixel (corner, outside the rect and the
        // box) is the scene background in both.
        let expected_bg = expected_background_bytes(scene.background);
        assert!(
            (hudless[0] as i32 - expected_bg[0] as i32).abs() <= 4
                && (hudless[1] as i32 - expected_bg[1] as i32).abs() <= 4
                && (hudless[2] as i32 - expected_bg[2] as i32).abs() <= 4,
            "the HUD-less corner must be the scene background, got {:?} vs {expected_bg:?}",
            &hudless[0..4]
        );
        assert_eq!(
            inputs.hudless_colour.format(),
            wgpu::TextureFormat::Rgba8UnormSrgb
        );
    }

    #[test]
    fn frame_gen_exposure_jitter_and_frame_index_are_exposed() {
        let renderer = Renderer::new().unwrap();
        assert!(
            renderer.frame_gen_inputs().is_none(),
            "no inputs before the first render"
        );
        let scene = box_scene();
        let camera = render_camera_at(0.0);
        renderer.set_exposure(2.5);
        renderer
            .render_to_image_with_camera(&scene, 64, 64, &camera)
            .unwrap();
        let first = renderer.frame_gen_inputs().expect("inputs after a render");
        assert_eq!(first.exposure, 2.5);
        assert_eq!(first.jitter, [0.0, 0.0], "jitter off by default");
        assert_eq!(first.frame_index, 0);
        assert_eq!(first.camera_near, 0.1);
        assert_eq!(first.camera_far, 100.0);
        assert_eq!(first.vertical_fov_degrees, Some(55.0));
        assert_eq!(first.frame_time_seconds, 1.0 / 60.0);
        // Invalid exposure values are ignored, not clamped into
        // something surprising.
        renderer.set_exposure(f32::NAN);
        renderer.set_exposure(0.0);
        renderer.set_exposure(-1.0);
        assert_eq!(renderer.exposure(), 2.5);
        // Jitter on: the second frame carries the deterministic
        // Halton offset for its index, and the index advances.
        renderer.set_jitter_enabled(true);
        renderer
            .render_to_image_with_camera(&scene, 64, 64, &camera)
            .unwrap();
        let second = renderer.frame_gen_inputs().expect("inputs after a render");
        assert_eq!(second.frame_index, 1);
        assert_eq!(second.jitter, frame_gen::halton_jitter(1));
        // Halton in f32 arithmetic is 1 ulp off the exact 1/6 —
        // pin it approximately, exactly as the unit test does.
        assert!(
            (second.jitter[0] - -0.25).abs() < 1e-6
                && (second.jitter[1] - 1.0 / 6.0).abs() < 1e-6,
            "frame 1 jitter must be Halton(2,3) - 0.5, was {:?}",
            second.jitter
        );
        // A caller-supplied frame time overrides the measured one.
        renderer.set_frame_time_seconds(0.033);
        renderer
            .render_to_image_with_camera(&scene, 64, 64, &camera)
            .unwrap();
        let third = renderer.frame_gen_inputs().expect("inputs after a render");
        assert_eq!(third.frame_time_seconds, 0.033);
        assert_eq!(third.frame_index, 2);
    }

    #[test]
    fn frame_gen_to_dlss_inputs_validates() {
        let renderer = Renderer::new().unwrap();
        let scene = box_scene();
        let camera = render_camera_at(0.0);
        renderer.set_frame_time_seconds(1.0 / 60.0);
        renderer.set_jitter_enabled(true);
        renderer
            .render_to_image_with_camera(&scene, 64, 64, &camera)
            .unwrap();
        let inputs = renderer.frame_gen_inputs().expect("inputs after a render");
        let colour = renderer.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("dlss-test-colour"),
            size: wgpu::Extent3d {
                width: 64,
                height: 64,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let output = renderer.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("dlss-test-output"),
            size: wgpu::Extent3d {
                width: 64,
                height: 64,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let bundle = inputs
            .to_dlss_inputs(&colour, &output)
            .expect("DLSS inputs on the lavapipe Vulkan backend");
        let dlss_inputs = &bundle.inputs;
        assert!(
            dlss_inputs.validate().is_ok(),
            "the bridged DLSS inputs must validate: {:?}",
            dlss_inputs.validate().err()
        );
        assert_eq!(dlss_inputs.width, 64);
        assert_eq!(dlss_inputs.height, 64);
        assert_eq!(dlss_inputs.mvec_scale_x, 1.0);
        assert_eq!(dlss_inputs.mvec_scale_y, 1.0);
        assert!(dlss_inputs.reset, "first frame has no history");
        assert_eq!(dlss_inputs.backbuffer_frame_id, 0);
        assert!(dlss_inputs.hud_less.is_some());
        assert!(dlss_inputs.camera_motion_included);
        assert!(!dlss_inputs.color_buffers_hdr);
        assert!(!dlss_inputs.depth_inverted);
        assert!(!dlss_inputs.ortho_projection);
        // Pixel jitter -> clip-space jitter: 2*jx/width, -2*jy/height.
        let jitter = frame_gen::halton_jitter(0);
        assert_eq!(
            dlss_inputs.jitter_x,
            2.0 * jitter[0] / 64.0,
            "jitter x in clip space"
        );
        assert_eq!(
            dlss_inputs.jitter_y,
            -2.0 * jitter[1] / 64.0,
            "jitter y in clip space, flipped for NDC"
        );
        // The camera matrix is the unjittered view-projection,
        // transposed to row-major.
        assert_eq!(
            dlss_inputs.camera_view_to_clip,
            Some(frame_gen::transpose_4x4(inputs.view_proj))
        );
        // A mismatched colour size is rejected rather than bridged.
        let small = renderer.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("dlss-test-small"),
            size: wgpu::Extent3d {
                width: 32,
                height: 32,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        assert!(
            inputs.to_dlss_inputs(&small, &output).is_none(),
            "mismatched colour size must not bridge"
        );
    }

    #[test]
    fn gpu_stats_for_scene_come_from_the_real_caches() {
        let renderer = Renderer::new().unwrap();
        let bytes = encode_test_png([0, 255, 0, 255]);
        let path = write_temp_png("sprite-green", &bytes);
        let mut scene = blank_scene();
        scene
            .objects
            .push(GameObject::sprite_2d("s1", "Leaf", path.to_str().unwrap()));
        scene
            .objects
            .push(GameObject::sprite_2d("s2", "Ghost", "sprites/missing.png"));
        let mut cube = GameObject::model_3d("b1", "Crate", "models/crate.glb");
        cube.kind = ObjectKind::Box3d;
        scene.objects.push(cube);
        let stats = renderer.gpu_stats_for_scene(&scene).unwrap();
        assert_eq!(stats.sprite_texture_bytes, 2 * 2 * 4, "real 2x2 PNG bytes");
        assert_eq!(stats.sprite_texture_count, 1);
        assert_eq!(stats.untextured_sprite_objects, 1, "missing PNG");
        assert_eq!(
            stats.mesh_vertex_bytes,
            36 * 32,
            "fallback cube is 36 real vertices"
        );
        assert_eq!(
            stats.uncached_model_objects, 0,
            "Box3d cost is counted, not assumed"
        );
        assert_eq!(stats.shadow_map_bytes, 0, "no shadow caster");
        std::fs::remove_file(&path).ok();
    }
}
