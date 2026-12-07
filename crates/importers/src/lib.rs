//! STANBEYOND Spark — importers v0.1
//!
//! Normalises 3D model imports to one internal glTF-like shape,
//! [`ImportedModel`]. GLB is canonical (SPEC §2, §4).
//!
//! Supported in v0.1 (all actually exercised by the tests in this crate):
//! - GLB / glTF via the `gltf` crate (1.4.1, MIT OR Apache-2.0).
//! - OBJ via a small hand parser in this crate (vertices/faces, plus
//!   `.mtl` material names when a `mtllib` is present).
//! - FBX via the `ufbx` crate (0.11.5, MIT OR Unlicense bindings over
//!   the MIT ufbx C library).
//!
//! Roadmap formats (DAE, USD/USDZ, .blend, Alembic, DXF, X3D/VRML) are
//! NOT implemented in v0.1 — see README.md for the honest per-format
//! status table. Nothing here claims support that was not tested.
//!
//! Mesh analysis: every import also computes an engine-core `MeshInfo`
//! (bounding-box extents, vertex/triangle counts, convexity + terrain
//! flags — see [`analyze_mesh`]) and `to_game_object` attaches it via
//! `pick_collider`, so the physics crate can build the right collider
//! without re-analyzing the mesh.

use engine_core::{pick_collider, GameObject, MeshInfo, ObjectKind};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;

// ---------------------------------------------------------------------------
// Internal normalised model
// ---------------------------------------------------------------------------

/// The format an import came from. GLB is canonical.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelFormat {
    Glb,
    Gltf,
    Obj,
    Fbx,
}

/// One imported model, normalised to an internal glTF-like shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportedModel {
    /// Source path as given (asset path used by the engine).
    pub source_path: String,
    pub format: ModelFormat,
    pub name: String,
    pub mesh_count: usize,
    pub node_names: Vec<String>,
    pub material_count: usize,
    /// Named materials, when the source carries them.
    #[serde(default)]
    pub material_names: Vec<String>,
    pub vertex_count: usize,
    pub triangle_count: usize,
    /// Mesh analysis for auto-colliders (extents, convexity, terrain).
    /// `None` when the source carried no usable positions.
    #[serde(default)]
    pub mesh_info: Option<MeshInfo>,
    /// Triangle-list geometry for renderers and downstream asset tools.
    /// Older serialized models deserialize with no geometry.
    #[serde(default)]
    pub primitives: Vec<ImportedPrimitive>,
    /// Decoded source glTF images, normalized to RGBA8 without gamma conversion.
    /// Base-colour consumers should upload these as sRGB textures.
    #[serde(default)]
    pub images: Vec<ImportedImage>,
    /// glTF texture-to-image mapping and sampler state.
    #[serde(default)]
    pub textures: Vec<ImportedTexture>,
}

/// glTF alpha rendering mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImportedAlphaMode {
    #[default]
    Opaque,
    Mask,
    Blend,
}

/// Texture address mode retained from a glTF sampler.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportedWrapMode {
    ClampToEdge,
    MirroredRepeat,
    #[default]
    Repeat,
}

/// Texture sampling filter. Mipmap filters are reduced to their texel filter
/// because the renderer currently uploads one mip level.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportedFilterMode {
    Nearest,
    #[default]
    Linear,
}

/// Sampler state retained for a glTF texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedSampler {
    #[serde(default)]
    pub wrap_s: ImportedWrapMode,
    #[serde(default)]
    pub wrap_t: ImportedWrapMode,
    #[serde(default)]
    pub mag_filter: ImportedFilterMode,
    #[serde(default)]
    pub min_filter: ImportedFilterMode,
}

impl Default for ImportedSampler {
    fn default() -> Self {
        Self {
            wrap_s: ImportedWrapMode::Repeat,
            wrap_t: ImportedWrapMode::Repeat,
            mag_filter: ImportedFilterMode::Linear,
            min_filter: ImportedFilterMode::Linear,
        }
    }
}

/// Decoded glTF image pixels, stored row-major from the top-left.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportedImage {
    pub width: u32,
    pub height: u32,
    pub rgba8: Vec<u8>,
}

/// glTF texture maps a texture-table index to an image and sampler.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportedTexture {
    pub image_index: usize,
    #[serde(default)]
    pub sampler: ImportedSampler,
}

/// PBR factors available on a glTF primitive's assigned material.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ImportedPbrFactors {
    pub base_color_factor: [f32; 4],
    pub metallic_factor: f32,
    pub roughness_factor: f32,
}

/// One triangle-list primitive in model-local coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportedPrimitive {
    /// Vertex positions in model-local coordinates.
    pub positions: Vec<[f32; 3]>,
    /// Optional source vertex normals, transformed into model-local coordinates.
    /// Older serialized primitives and formats without normals use generated normals.
    #[serde(default)]
    pub normals: Vec<[f32; 3]>,
    /// Triangle-list indices into `positions` (three indices per triangle).
    pub indices: Vec<u32>,
    /// Index into the source format's material table, when available.
    /// This may not index `ImportedModel::material_names`, because source
    /// formats can contain unnamed materials.
    #[serde(default)]
    pub material_index: Option<usize>,
    /// glTF PBR factors; absent for formats/materials without this data.
    /// Older serialized primitives default this to `None`.
    #[serde(default)]
    pub pbr_factors: Option<ImportedPbrFactors>,
    /// UV coordinates for the base-colour texture's selected TEXCOORD set.
    /// Empty when the primitive did not provide those coordinates.
    #[serde(default)]
    pub tex_coords: Vec<[f32; 2]>,
    /// UV coordinates for the metallic-roughness texture's selected
    /// TEXCOORD set. Empty when no such texture or attribute is present.
    #[serde(default)]
    pub metallic_roughness_tex_coords: Vec<[f32; 2]>,
    /// UV coordinates for the normal texture's selected TEXCOORD set.
    #[serde(default)]
    pub normal_tex_coords: Vec<[f32; 2]>,
    /// The source glTF texture-table index for the base-colour map.
    #[serde(default)]
    pub base_color_texture: Option<usize>,
    /// The TEXCOORD set selected by the base-colour texture info.
    #[serde(default)]
    pub tex_coord_set: u32,
    /// The source glTF texture-table index for the metallic-roughness map.
    #[serde(default)]
    pub metallic_roughness_texture: Option<usize>,
    /// The TEXCOORD set selected by the metallic-roughness texture info.
    #[serde(default)]
    pub metallic_roughness_tex_coord_set: u32,
    /// The source glTF texture-table index for the tangent-space normal map.
    #[serde(default)]
    pub normal_texture: Option<usize>,
    /// The TEXCOORD set selected by the normal texture info.
    #[serde(default)]
    pub normal_tex_coord_set: u32,
    /// glTF normal texture strength (default 1.0).
    #[serde(default = "default_normal_scale")]
    pub normal_scale: f32,
    /// Alpha interpretation for the material. Defaults to Opaque for legacy data.
    #[serde(default)]
    pub alpha_mode: ImportedAlphaMode,
    /// Alpha threshold used by MASK materials (default 0.5).
    #[serde(default = "default_alpha_cutoff")]
    pub alpha_cutoff: f32,
}

fn default_alpha_cutoff() -> f32 {
    0.5
}

fn default_normal_scale() -> f32 {
    1.0
}

impl ImportedModel {
    /// Convert into an engine scene object: a `Model3d` GameObject whose
    /// asset is the imported file's path. `id`/`name` are the scene-side
    /// identifiers (defaults: derived from the model name).
    ///
    /// Runs `pick_collider(Model3d, mesh_info, is_static)` and stores the
    /// result in `auto_collider.picked`, and maps it onto
    /// `physics.shape` via `ColliderKind::to_shape()`, so the physics
    /// crate can build the right collider without re-analyzing the mesh.
    /// Dynamic by default (see [`ImportedModel::to_game_object_with_static`]).
    pub fn to_game_object(&self, id: &str) -> GameObject {
        self.to_game_object_with_static(id, false)
    }

    /// Like [`ImportedModel::to_game_object`], but marks the object
    /// static first: static concave meshes pick `Trimesh`, where the
    /// same mesh dynamic picks `ConvexHull` (see `pick_collider`).
    pub fn to_game_object_with_static(&self, id: &str, is_static: bool) -> GameObject {
        let mut obj = GameObject::model_3d(id, &self.name, &self.source_path);
        obj.kind = ObjectKind::Model3d;
        obj.physics.is_static = is_static;
        let picked = pick_collider(ObjectKind::Model3d, self.mesh_info.as_ref(), is_static);
        obj.auto_collider.picked = Some(picked);
        obj.physics.shape = picked.to_shape();
        obj
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("cannot read {0}: {1}")]
    Io(String, #[source] std::io::Error),
    #[error("glTF parse failed for {0}: {1}")]
    Gltf(String, String),
    #[error("OBJ parse failed for {0}: {1}")]
    Obj(String, String),
    #[error("FBX parse failed for {0}: {1}")]
    Fbx(String, String),
    #[error("unsupported extension '{0}' (see README.md for the format table)")]
    Unsupported(String),
}

pub type ImportResult<T> = Result<T, ImportError>;

/// Dispatch on file extension: `.glb` / `.gltf`, `.obj`, `.fbx`.
pub fn import_file(path: &Path) -> ImportResult<ImportedModel> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    match ext.as_str() {
        "glb" => import_glb(path),
        "gltf" => import_gltf(path),
        "obj" => import_obj(path),
        "fbx" => import_fbx(path),
        other => Err(ImportError::Unsupported(other.to_string())),
    }
}

/// Dispatch on raw bytes + a claimed extension (no file on disk).
pub fn import_bytes(bytes: &[u8], ext: &str, source_name: &str) -> ImportResult<ImportedModel> {
    match ext.to_lowercase().as_str() {
        "glb" => import_glb_bytes(bytes, source_name),
        "gltf" => import_gltf_bytes(bytes, source_name),
        "obj" => parse_obj_bytes(bytes, source_name),
        "fbx" => import_fbx_bytes(bytes, source_name),
        other => Err(ImportError::Unsupported(other.to_string())),
    }
}

/// Resolve external buffer files referenced by a JSON glTF document.
/// Data URIs and the embedded GLB binary chunk have no sidecar path.
/// URI decoding and `file:` handling match the glTF crate's importer.
fn resolve_external_gltf_uri(path: &Path, uri: &str) -> ImportResult<Option<std::path::PathBuf>> {
    if uri.starts_with("data:") {
        return Ok(None);
    }
    let base_dir = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let external_path = if uri
        .get(..7)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("file://"))
    {
        let uri_path = &uri[7..];
        let uri_path = if uri_path.starts_with('/') {
            uri_path
        } else {
            let authority_end = uri_path.find('/').unwrap_or(uri_path.len());
            let authority = &uri_path[..authority_end];
            if !authority.eq_ignore_ascii_case("localhost") {
                return Ok(None);
            }
            if authority_end == uri_path.len() {
                "/"
            } else {
                &uri_path[authority_end..]
            }
        };
        let decoded = urlencoding::decode(uri_path)
            .map_err(|error| ImportError::Gltf(path.display().to_string(), error.to_string()))?;
        let decoded_path = if cfg!(windows)
            && decoded.starts_with('/')
            && decoded.as_bytes().get(2) == Some(&b':')
        {
            &decoded[1..]
        } else {
            decoded.as_ref()
        };
        std::path::PathBuf::from(decoded_path)
    } else if uri
        .get(..5)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:"))
    {
        let decoded = urlencoding::decode(&uri[5..])
            .map_err(|error| ImportError::Gltf(path.display().to_string(), error.to_string()))?;
        std::path::PathBuf::from(decoded.as_ref())
    } else if uri.contains(':') {
        // Unsupported schemes are not local files; the importer reports
        // them if the asset is loaded.
        return Ok(None);
    } else {
        let decoded = urlencoding::decode(uri)
            .map_err(|error| ImportError::Gltf(path.display().to_string(), error.to_string()))?;
        base_dir.join(decoded.as_ref())
    };
    Ok(Some(external_path))
}

/// Resolve external buffer files referenced by a glTF document.
/// Data URIs and the embedded GLB binary chunk have no sidecar path.
pub fn external_gltf_buffer_paths(
    path: &Path,
    bytes: &[u8],
) -> ImportResult<Vec<std::path::PathBuf>> {
    let gltf = gltf::Gltf::from_slice(bytes)
        .map_err(|error| ImportError::Gltf(path.display().to_string(), error.to_string()))?;
    gltf.document
        .buffers()
        .filter_map(|buffer| match buffer.source() {
            gltf::buffer::Source::Uri(uri) => Some(resolve_external_gltf_uri(path, uri)),
            gltf::buffer::Source::Bin => None,
        })
        .collect::<ImportResult<Vec<_>>>()
        .map(|paths| paths.into_iter().flatten().collect())
}

/// Resolve external image files referenced by a glTF document. Images in
/// data URIs or buffer views (including GLB-embedded images) are not sidecars.
pub fn external_gltf_image_paths(
    path: &Path,
    bytes: &[u8],
) -> ImportResult<Vec<std::path::PathBuf>> {
    let gltf = gltf::Gltf::from_slice(bytes)
        .map_err(|error| ImportError::Gltf(path.display().to_string(), error.to_string()))?;
    gltf.document
        .images()
        .filter_map(|image| match image.source() {
            gltf::image::Source::Uri { uri, .. } => Some(resolve_external_gltf_uri(path, uri)),
            gltf::image::Source::View { .. } => None,
        })
        .collect::<ImportResult<Vec<_>>>()
        .map(|paths| paths.into_iter().flatten().collect())
}

// ---------------------------------------------------------------------------
// Mesh analysis (auto-collider input)
// ---------------------------------------------------------------------------

/// Upper bound on vertex*triangle pairs for the exact convexity test.
/// Above this, [`analyze_mesh`] reports `is_convex = false` (the safe
/// direction: a non-convex pick gets Trimesh/ConvexHull, never a wrong
/// Box) instead of running an O(V*T) test for minutes.
pub const CONVEXITY_TEST_BUDGET: u64 = 50_000_000;

/// Minimum vertices for the terrain test: a lone quad is a floor, not
/// a terrain.
pub const TERRAIN_MIN_VERTICES: usize = 25;

/// Fraction of vertices whose (x, z) must be unique for the terrain
/// test (heightfields have y = f(x, z), so (x, z) never repeats;
/// ordinary meshes repeat (x, z) constantly, e.g. a box reuses 4
/// (x, z) pairs across its 24 vertices).
pub const TERRAIN_UNIQUE_XZ_RATIO: f64 = 0.9;

/// Analyze a triangle soup into an engine-core [`MeshInfo`].
///
/// - `extents`: axis-aligned bounding-box size (max - min per axis).
/// - `vertex_count` / `triangle_count`: from the soup as given.
/// - `is_convex`: EXACT test for closed, consistently outward-wound
///   meshes — the mesh is convex iff EVERY vertex lies on the interior
///   side of EVERY triangle's plane (within epsilon), with early exit
///   on the first violation. Degenerate (zero-area) triangles are
///   skipped: they define no plane. Flat / open / inconsistently-wound
///   meshes pass vacuously or fail into `false`; both directions are
///   documented, not hidden. A single triangle is convex by this test
///   (vacuous). Above [`CONVEXITY_TEST_BUDGET`] pairs the test is
///   skipped and the mesh is reported non-convex (safe direction).
/// - `is_terrain`: true only when the mesh looks like a heightfield:
///   at least [`TERRAIN_MIN_VERTICES`] vertices AND more than
///   [`TERRAIN_UNIQUE_XZ_RATIO`] of (x, z) pairs unique (bit-exact).
///   No name guessing: a mesh called "terrain" that is not shaped like
///   a heightfield is NOT flagged, and an unnamed grid that is shaped
///   like one IS flagged.
///
/// All three importers feed this function the same way (GLB: POSITION +
/// index accessors; OBJ: `v` positions + fan-triangulated faces; FBX:
/// `vertex_position` + `faces`/`vertex_indices`). Per-format notes in
/// README.md.
pub fn analyze_mesh(positions: &[[f32; 3]], indices: &[u32]) -> MeshInfo {
    let vertex_count = positions.len() as u32;
    let triangle_count = (indices.len() / 3) as u32;
    let mut extents = [0.0f32; 3];
    if !positions.is_empty() {
        let mut min = positions[0];
        let mut max = positions[0];
        for p in positions {
            for i in 0..3 {
                if p[i] < min[i] {
                    min[i] = p[i];
                }
                if p[i] > max[i] {
                    max[i] = p[i];
                }
            }
        }
        for i in 0..3 {
            // MeshInfo stores f32 extents; saturate a finite coordinate
            // range beyond that representable span instead of emitting inf.
            let extent = f64::from(max[i]) - f64::from(min[i]);
            extents[i] = extent.min(f64::from(f32::MAX)) as f32;
        }
    }
    let is_convex = test_convex(positions, indices);
    let is_terrain = test_terrain(positions);
    MeshInfo {
        vertex_count,
        triangle_count,
        is_convex,
        is_terrain,
        extents,
    }
}

fn test_convex(positions: &[[f32; 3]], indices: &[u32]) -> bool {
    let n_tris = indices.len() / 3;
    if positions.is_empty() || n_tris == 0 {
        return false;
    }
    // Defensive: a malformed index or non-finite position must report
    // non-convex, never panic or accidentally pass comparisons with NaN.
    if indices.iter().any(|&i| i as usize >= positions.len())
        || positions.iter().flatten().any(|value| !value.is_finite())
    {
        return false;
    }
    let pairs = positions.len() as u64 * n_tris as u64;
    if pairs > CONVEXITY_TEST_BUDGET {
        return false;
    }

    // Normalize in f64 before taking differences/cross products. Direct
    // f32 products overflow for otherwise valid large meshes, while the
    // normalization also makes the tolerance independent of world offset
    // and uniform scale.
    let mut min = [f64::INFINITY; 3];
    let mut max = [f64::NEG_INFINITY; 3];
    for position in positions {
        for axis in 0..3 {
            let value = f64::from(position[axis]);
            min[axis] = min[axis].min(value);
            max[axis] = max[axis].max(value);
        }
    }
    let scale = (0..3)
        .map(|axis| max[axis] - min[axis])
        .fold(0.0f64, f64::max);
    if scale == 0.0 {
        return true;
    }
    let normalized: Vec<[f64; 3]> = positions
        .iter()
        .map(|position| {
            [
                (f64::from(position[0]) - min[0]) / scale,
                (f64::from(position[1]) - min[1]) / scale,
                (f64::from(position[2]) - min[2]) / scale,
            ]
        })
        .collect();
    let sub = |a: [f64; 3], b: [f64; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    let cross = |a: [f64; 3], b: [f64; 3]| {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];

    // After normalization, the maximum mesh extent is one, so the
    // relative area and plane-side tolerances have no scale factor.
    let area_sq_eps = 1e-12;
    for triangle in indices.chunks_exact(3) {
        let a = normalized[triangle[0] as usize];
        let b = normalized[triangle[1] as usize];
        let c = normalized[triangle[2] as usize];
        let normal = cross(sub(b, a), sub(c, a));
        let normal_sq = dot(normal, normal);
        if normal_sq < area_sq_eps {
            continue; // Degenerate triangle: no plane to test.
        }
        let eps = 1e-4 * normal_sq.sqrt();
        for vertex in &normalized {
            if dot(normal, sub(*vertex, a)) > eps {
                return false;
            }
        }
    }
    true
}

fn test_terrain(positions: &[[f32; 3]]) -> bool {
    if positions.len() < TERRAIN_MIN_VERTICES {
        return false;
    }
    let mut seen: HashSet<(u32, u32)> = HashSet::new();
    for p in positions {
        seen.insert((p[0].to_bits(), p[2].to_bits()));
    }
    seen.len() as f64 / positions.len() as f64 > TERRAIN_UNIQUE_XZ_RATIO
}

// ---------------------------------------------------------------------------
// GLB / glTF (gltf crate)
// ---------------------------------------------------------------------------

pub fn import_glb(path: &Path) -> ImportResult<ImportedModel> {
    let (doc, buffers, images) = gltf::import(path)
        .map_err(|e| ImportError::Gltf(path.display().to_string(), e.to_string()))?;
    from_gltf_document(
        &doc,
        &buffers,
        &images,
        &path.display().to_string(),
        ModelFormat::Glb,
    )
}

pub fn import_gltf(path: &Path) -> ImportResult<ImportedModel> {
    // gltf::import resolves both external buffers and external images
    // relative to this file.
    let (doc, buffers, images) = gltf::import(path)
        .map_err(|e| ImportError::Gltf(path.display().to_string(), e.to_string()))?;
    from_gltf_document(
        &doc,
        &buffers,
        &images,
        &path.display().to_string(),
        ModelFormat::Gltf,
    )
}

/// Import JSON glTF bytes. Embedded data-URI buffers are supported;
/// external file references cannot be resolved without a base path and
/// are returned as a glTF import error.
pub fn import_gltf_bytes(bytes: &[u8], source_name: &str) -> ImportResult<ImportedModel> {
    let (doc, buffers, images) = gltf::import_slice(bytes)
        .map_err(|e| ImportError::Gltf(source_name.to_string(), e.to_string()))?;
    from_gltf_document(&doc, &buffers, &images, source_name, ModelFormat::Gltf)
}
pub fn import_glb_bytes(bytes: &[u8], source_name: &str) -> ImportResult<ImportedModel> {
    let (doc, buffers, images) = gltf::import_slice(bytes)
        .map_err(|e| ImportError::Gltf(source_name.to_string(), e.to_string()))?;
    from_gltf_document(&doc, &buffers, &images, source_name, ModelFormat::Glb)
}

fn gltf_triangle_indices(mode: gltf::mesh::Mode, source: &[u32]) -> Vec<u32> {
    match mode {
        gltf::mesh::Mode::Triangles => source
            .chunks_exact(3)
            .flat_map(|triangle| triangle.iter().copied())
            .collect(),
        gltf::mesh::Mode::TriangleStrip => {
            let mut triangles =
                Vec::with_capacity(source.len().saturating_sub(2).saturating_mul(3));
            for i in 0..source.len().saturating_sub(2) {
                if i % 2 == 0 {
                    triangles.extend_from_slice(&[source[i], source[i + 1], source[i + 2]]);
                } else {
                    triangles.extend_from_slice(&[source[i + 1], source[i], source[i + 2]]);
                }
            }
            triangles
        }
        gltf::mesh::Mode::TriangleFan => {
            let mut triangles =
                Vec::with_capacity(source.len().saturating_sub(2).saturating_mul(3));
            for i in 1..source.len().saturating_sub(1) {
                triangles.extend_from_slice(&[source[0], source[i], source[i + 1]]);
            }
            triangles
        }
        gltf::mesh::Mode::Points
        | gltf::mesh::Mode::Lines
        | gltf::mesh::Mode::LineLoop
        | gltf::mesh::Mode::LineStrip => Vec::new(),
    }
}

type GltfMatrix = [[f32; 4]; 4];

fn identity_gltf_matrix() -> GltfMatrix {
    [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

fn multiply_gltf_matrices(parent: GltfMatrix, local: GltfMatrix) -> GltfMatrix {
    let mut world = [[0.0; 4]; 4];
    for column in 0..4 {
        for row in 0..4 {
            for inner in 0..4 {
                world[column][row] += parent[inner][row] * local[column][inner];
            }
        }
    }
    world
}

fn transform_gltf_position(matrix: &GltfMatrix, position: [f32; 3]) -> [f32; 3] {
    [
        matrix[0][0] * position[0]
            + matrix[1][0] * position[1]
            + matrix[2][0] * position[2]
            + matrix[3][0],
        matrix[0][1] * position[0]
            + matrix[1][1] * position[1]
            + matrix[2][1] * position[2]
            + matrix[3][1],
        matrix[0][2] * position[0]
            + matrix[1][2] * position[1]
            + matrix[2][2] * position[2]
            + matrix[3][2],
    ]
}

/// Transform a direction using the inverse-transpose of a glTF node's linear
/// transform, then normalize it. Singular transforms return `None` so callers
/// can fall back to geometry-derived normals rather than emitting invalid data.
fn transform_gltf_normal(matrix: &GltfMatrix, normal: [f32; 3]) -> Option<[f32; 3]> {
    let a = matrix[0][0];
    let b = matrix[1][0];
    let c = matrix[2][0];
    let d = matrix[0][1];
    let e = matrix[1][1];
    let f = matrix[2][1];
    let g = matrix[0][2];
    let h = matrix[1][2];
    let i = matrix[2][2];
    let determinant = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
    if !determinant.is_finite() || determinant.abs() <= 1.0e-12 {
        return None;
    }
    let inverse_transpose = [
        [e * i - f * h, f * g - d * i, d * h - e * g],
        [c * h - b * i, a * i - c * g, b * g - a * h],
        [b * f - c * e, c * d - a * f, a * e - b * d],
    ];
    let transformed = [
        (inverse_transpose[0][0] * normal[0]
            + inverse_transpose[0][1] * normal[1]
            + inverse_transpose[0][2] * normal[2])
            / determinant,
        (inverse_transpose[1][0] * normal[0]
            + inverse_transpose[1][1] * normal[1]
            + inverse_transpose[1][2] * normal[2])
            / determinant,
        (inverse_transpose[2][0] * normal[0]
            + inverse_transpose[2][1] * normal[1]
            + inverse_transpose[2][2] * normal[2])
            / determinant,
    ];
    let length = (transformed[0] * transformed[0]
        + transformed[1] * transformed[1]
        + transformed[2] * transformed[2])
        .sqrt();
    if !length.is_finite() || length <= 1.0e-10 {
        return None;
    }
    Some([
        transformed[0] / length,
        transformed[1] / length,
        transformed[2] / length,
    ])
}

fn gltf_matrix_determinant_3x3(matrix: &GltfMatrix) -> f32 {
    let a = matrix[0][0];
    let b = matrix[1][0];
    let c = matrix[2][0];
    let d = matrix[0][1];
    let e = matrix[1][1];
    let f = matrix[2][1];
    let g = matrix[0][2];
    let h = matrix[1][2];
    let i = matrix[2][2];
    a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g)
}

/// Select the active scene roots, falling back to unparented nodes when a
/// document has no scenes. `None` means the file has no nodes at all.
fn gltf_scene_roots(doc: &gltf::Document) -> Option<Vec<gltf::Node<'_>>> {
    if let Some(scene) = doc.default_scene().or_else(|| doc.scenes().next()) {
        return Some(scene.nodes().collect());
    }

    let nodes: Vec<_> = doc.nodes().collect();
    if nodes.is_empty() {
        return None;
    }
    let child_indices: HashSet<usize> = nodes
        .iter()
        .flat_map(|node| node.children().map(|child| child.index()))
        .collect();
    Some(
        nodes
            .into_iter()
            .filter(|node| !child_indices.contains(&node.index()))
            .collect(),
    )
}

fn u16_channel_to_u8(bytes: &[u8]) -> u8 {
    let value = u16::from_le_bytes([bytes[0], bytes[1]]) as u32;
    ((value * 255 + 32_767) / 65_535) as u8
}

fn float_channel_to_u8(bytes: &[u8]) -> u8 {
    let value = f32::from_ne_bytes(bytes.try_into().expect("four-byte float channel"));
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn rgba8_from_gltf_image(image: &gltf::image::Data) -> ImportedImage {
    let pixel_count = image.width as usize * image.height as usize;
    let mut rgba8 = Vec::with_capacity(pixel_count.saturating_mul(4));
    match image.format {
        gltf::image::Format::R8 => {
            for pixel in image.pixels.chunks_exact(1) {
                rgba8.extend_from_slice(&[pixel[0], pixel[0], pixel[0], 255]);
            }
        }
        gltf::image::Format::R8G8 => {
            for pixel in image.pixels.chunks_exact(2) {
                rgba8.extend_from_slice(&[pixel[0], pixel[0], pixel[0], pixel[1]]);
            }
        }
        gltf::image::Format::R8G8B8 => {
            for pixel in image.pixels.chunks_exact(3) {
                rgba8.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]);
            }
        }
        gltf::image::Format::R8G8B8A8 => rgba8.extend_from_slice(&image.pixels),
        gltf::image::Format::R16 => {
            for pixel in image.pixels.chunks_exact(2) {
                let r = u16_channel_to_u8(pixel);
                rgba8.extend_from_slice(&[r, r, r, 255]);
            }
        }
        gltf::image::Format::R16G16 => {
            for pixel in image.pixels.chunks_exact(4) {
                let r = u16_channel_to_u8(&pixel[0..2]);
                rgba8.extend_from_slice(&[r, r, r, u16_channel_to_u8(&pixel[2..4])]);
            }
        }
        gltf::image::Format::R16G16B16 => {
            for pixel in image.pixels.chunks_exact(6) {
                rgba8.extend_from_slice(&[
                    u16_channel_to_u8(&pixel[0..2]),
                    u16_channel_to_u8(&pixel[2..4]),
                    u16_channel_to_u8(&pixel[4..6]),
                    255,
                ]);
            }
        }
        gltf::image::Format::R16G16B16A16 => {
            for pixel in image.pixels.chunks_exact(8) {
                for channel in pixel.chunks_exact(2) {
                    rgba8.push(u16_channel_to_u8(channel));
                }
            }
        }
        gltf::image::Format::R32G32B32FLOAT => {
            for pixel in image.pixels.chunks_exact(12) {
                rgba8.extend_from_slice(&[
                    float_channel_to_u8(&pixel[0..4]),
                    float_channel_to_u8(&pixel[4..8]),
                    float_channel_to_u8(&pixel[8..12]),
                    255,
                ]);
            }
        }
        gltf::image::Format::R32G32B32A32FLOAT => {
            for pixel in image.pixels.chunks_exact(16) {
                for channel in pixel.chunks_exact(4) {
                    rgba8.push(float_channel_to_u8(channel));
                }
            }
        }
    }
    debug_assert_eq!(rgba8.len(), pixel_count.saturating_mul(4));
    ImportedImage {
        width: image.width,
        height: image.height,
        rgba8,
    }
}

fn imported_sampler(texture: gltf::Texture<'_>) -> ImportedSampler {
    let sampler = texture.sampler();
    let wrap = |mode| match mode {
        gltf::texture::WrappingMode::ClampToEdge => ImportedWrapMode::ClampToEdge,
        gltf::texture::WrappingMode::MirroredRepeat => ImportedWrapMode::MirroredRepeat,
        gltf::texture::WrappingMode::Repeat => ImportedWrapMode::Repeat,
    };
    let min_filter = match sampler.min_filter() {
        Some(
            gltf::texture::MinFilter::Nearest
            | gltf::texture::MinFilter::NearestMipmapNearest
            | gltf::texture::MinFilter::NearestMipmapLinear,
        ) => ImportedFilterMode::Nearest,
        _ => ImportedFilterMode::Linear,
    };
    let mag_filter = match sampler.mag_filter() {
        Some(gltf::texture::MagFilter::Nearest) => ImportedFilterMode::Nearest,
        _ => ImportedFilterMode::Linear,
    };
    ImportedSampler {
        wrap_s: wrap(sampler.wrap_s()),
        wrap_t: wrap(sampler.wrap_t()),
        mag_filter,
        min_filter,
    }
}

fn from_gltf_document(
    doc: &gltf::Document,
    buffers: &[gltf::buffer::Data],
    images: &[gltf::image::Data],
    source_name: &str,
    format: ModelFormat,
) -> ImportResult<ImportedModel> {
    let mut vertex_count = 0usize;
    let mut triangle_count = 0usize;
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let mut primitives = Vec::new();
    let mut append_mesh = |mesh: gltf::Mesh<'_>, transform: GltfMatrix| -> ImportResult<()> {
        let mirrored = gltf_matrix_determinant_3x3(&transform) < 0.0;
        for prim in mesh.primitives() {
            let material = prim.material();
            let pbr = material.pbr_metallic_roughness();
            let pbr_factors = material.index().map(|_| ImportedPbrFactors {
                base_color_factor: pbr.base_color_factor(),
                metallic_factor: pbr.metallic_factor(),
                roughness_factor: pbr.roughness_factor(),
            });
            let base_color_info = pbr.base_color_texture();
            let base_color_texture = base_color_info.as_ref().map(|info| info.texture().index());
            let metallic_roughness_info = pbr.metallic_roughness_texture();
            let metallic_roughness_texture = metallic_roughness_info
                .as_ref()
                .map(|info| info.texture().index());
            let normal_info = material.normal_texture();
            let normal_texture = normal_info.as_ref().map(|info| info.texture().index());
            let normal_scale = normal_info
                .as_ref()
                .map(|info| info.scale())
                .unwrap_or_else(default_normal_scale);
            let tex_coord_set = base_color_info
                .as_ref()
                .map(|info| info.tex_coord())
                .unwrap_or(0);
            let metallic_roughness_tex_coord_set = metallic_roughness_info
                .as_ref()
                .map(|info| info.tex_coord())
                .unwrap_or(0);
            let normal_tex_coord_set = normal_info
                .as_ref()
                .map(|info| info.tex_coord())
                .unwrap_or(0);
            let alpha_mode = match material.alpha_mode() {
                gltf::material::AlphaMode::Opaque => ImportedAlphaMode::Opaque,
                gltf::material::AlphaMode::Mask => ImportedAlphaMode::Mask,
                gltf::material::AlphaMode::Blend => ImportedAlphaMode::Blend,
            };
            let alpha_cutoff = material.alpha_cutoff().unwrap_or_else(default_alpha_cutoff);
            let reader = prim.reader(|buffer| buffers.get(buffer.index()).map(|data| &data.0[..]));
            let base = positions.len() as u32;
            let primitive_positions: Vec<[f32; 3]> = reader
                .read_positions()
                .map(|positions| {
                    positions
                        .map(|position| transform_gltf_position(&transform, position))
                        .collect()
                })
                .unwrap_or_default();
            if primitive_positions
                .iter()
                .flatten()
                .any(|coordinate| !coordinate.is_finite())
            {
                return Err(ImportError::Gltf(
                    source_name.to_string(),
                    "node transform produced non-finite vertex positions".into(),
                ));
            }
            let normals = reader
                .read_normals()
                .map(|source_normals| {
                    source_normals
                        .map(|normal| transform_gltf_normal(&transform, normal))
                        .collect::<Option<Vec<_>>>()
                })
                .flatten()
                .filter(|normals| normals.len() == primitive_positions.len())
                .unwrap_or_default();
            positions.extend(primitive_positions.iter().copied());
            let n_verts = primitive_positions.len();
            vertex_count += n_verts;
            let tex_coords = if base_color_texture.is_some() {
                reader
                    .read_tex_coords(tex_coord_set)
                    .map(|coords| coords.into_f32().collect::<Vec<_>>())
                    .filter(|coords| coords.len() == n_verts)
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let metallic_roughness_tex_coords = if metallic_roughness_texture.is_some() {
                reader
                    .read_tex_coords(metallic_roughness_tex_coord_set)
                    .map(|coords| coords.into_f32().collect::<Vec<_>>())
                    .filter(|coords| coords.len() == n_verts)
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let normal_tex_coords = if normal_texture.is_some() {
                reader
                    .read_tex_coords(normal_tex_coord_set)
                    .map(|coords| coords.into_f32().collect::<Vec<_>>())
                    .filter(|coords| coords.len() == n_verts)
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let source_indices: Vec<u32> = if let Some(ind) = reader.read_indices() {
                ind.into_u32().collect()
            } else {
                // Unindexed primitive: sequential vertices; the primitive
                // mode below determines how those vertices form triangles.
                (0..n_verts as u32).collect()
            };
            let mut triangles = gltf_triangle_indices(prim.mode(), &source_indices);
            if mirrored {
                for triangle in triangles.chunks_exact_mut(3) {
                    triangle.swap(1, 2);
                }
            }
            triangle_count += triangles.len() / 3;
            indices.extend(triangles.iter().map(|index| index + base));
            if !primitive_positions.is_empty() {
                primitives.push(ImportedPrimitive {
                    positions: primitive_positions,
                    normals,
                    indices: triangles,
                    material_index: material.index(),
                    pbr_factors,
                    tex_coords,
                    metallic_roughness_tex_coords,
                    normal_tex_coords,
                    base_color_texture,
                    tex_coord_set,
                    metallic_roughness_texture,
                    metallic_roughness_tex_coord_set,
                    normal_texture,
                    normal_tex_coord_set,
                    normal_scale,
                    alpha_mode,
                    alpha_cutoff,
                });
            }
        }
        Ok(())
    };

    if let Some(roots) = gltf_scene_roots(doc) {
        let mut stack: Vec<_> = roots
            .into_iter()
            .rev()
            .map(|node| (node, identity_gltf_matrix()))
            .collect();
        while let Some((node, parent_transform)) = stack.pop() {
            let world_transform =
                multiply_gltf_matrices(parent_transform, node.transform().matrix());
            if world_transform
                .iter()
                .flatten()
                .any(|component| !component.is_finite())
            {
                return Err(ImportError::Gltf(
                    source_name.to_string(),
                    "composed node transform contains non-finite values".into(),
                ));
            }
            if let Some(mesh) = node.mesh() {
                append_mesh(mesh, world_transform)?;
            }
            let children: Vec<_> = node.children().collect();
            stack.extend(
                children
                    .into_iter()
                    .rev()
                    .map(|child| (child, world_transform)),
            );
        }
    } else {
        // Some mesh-only glTF documents have no node graph or scene. Keep
        // those usable by importing each mesh once with an identity transform.
        for mesh in doc.meshes() {
            append_mesh(mesh, identity_gltf_matrix())?;
        }
    }
    let node_names: Vec<String> = doc
        .nodes()
        .filter_map(|n| n.name().map(|s| s.to_string()))
        .collect();
    let name = doc
        .scenes()
        .next()
        .and_then(|s| s.name().map(|n| n.to_string()))
        .or_else(|| node_names.first().cloned())
        .unwrap_or_else(|| {
            Path::new(source_name)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("model")
                .to_string()
        });
    Ok(ImportedModel {
        source_path: source_name.to_string(),
        format,
        name,
        mesh_count: doc.meshes().len(),
        node_names,
        material_count: doc.materials().len(),
        material_names: doc
            .materials()
            .filter_map(|m| m.name().map(|s| s.to_string()))
            .collect(),
        vertex_count,
        triangle_count,
        mesh_info: if positions.is_empty() {
            None
        } else {
            Some(analyze_mesh(&positions, &indices))
        },
        primitives,
        images: images.iter().map(rgba8_from_gltf_image).collect(),
        textures: doc
            .textures()
            .map(|texture| ImportedTexture {
                image_index: texture.source().index(),
                sampler: imported_sampler(texture),
            })
            .collect(),
    })
}

// ---------------------------------------------------------------------------
// OBJ (hand parser — small, no extra dependency)
// ---------------------------------------------------------------------------

pub fn import_obj(path: &Path) -> ImportResult<ImportedModel> {
    let bytes = std::fs::read(path).map_err(|e| ImportError::Io(path.display().to_string(), e))?;
    parse_obj_bytes_with_base_dir(&bytes, &path.display().to_string(), path.parent())
}

/// Minimal OBJ parser: `v` vertices, `f` faces (triangulated by fan),
/// `o`/`g` object names, `mtllib` + `usemtl` material names.
/// Supports `f v`, `f v/vt`, `f v//vn`, `f v/vt/vn` and negative indices.
/// Positions and fan-triangulated indices feed [`analyze_mesh`].
pub fn parse_obj_bytes(bytes: &[u8], source_name: &str) -> ImportResult<ImportedModel> {
    parse_obj_bytes_with_base_dir(bytes, source_name, None)
}

fn parse_obj_bytes_with_base_dir(
    bytes: &[u8],
    source_name: &str,
    base_dir: Option<&Path>,
) -> ImportResult<ImportedModel> {
    let text = std::str::from_utf8(bytes)
        .map_err(|e| ImportError::Obj(source_name.to_string(), e.to_string()))?;
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut triangles: Vec<u32> = Vec::new();
    let mut vertex_count = 0usize;
    let mut triangle_count = 0usize;
    let mut object_names: Vec<String> = Vec::new();
    let mut material_names: Vec<String> = Vec::new();
    let mut mtllib: Option<String> = None;

    // Resolve one OBJ vertex reference ("v", "v/vt", "v//vn", "v/vt/vn",
    // negative = relative to the last vertex so far) to a 0-based index.
    let resolve = |token: &str, n_verts: usize| -> Result<u32, String> {
        let first = token.split('/').next().unwrap_or("");
        let raw: i64 = first
            .parse()
            .map_err(|_| format!("bad vertex index {token:?}"))?;
        let resolved = if raw < 0 {
            n_verts as i64 + raw
        } else {
            raw - 1
        };
        if resolved < 0 || resolved as usize >= n_verts {
            return Err(format!(
                "vertex index {raw} out of range ({n_verts} vertices)"
            ));
        }
        Ok(resolved as u32)
    };

    for (lineno, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(cmd) = parts.next() else { continue };
        match cmd {
            "v" => {
                let coords: Vec<&str> = parts.collect();
                if coords.len() < 3 {
                    return Err(ImportError::Obj(
                        source_name.to_string(),
                        format!("line {}: vertex needs 3 coords", lineno + 1),
                    ));
                }
                let mut p = [0.0f32; 3];
                for (i, c) in coords.iter().take(3).enumerate() {
                    let value: f32 = c.parse().map_err(|_| {
                        ImportError::Obj(
                            source_name.to_string(),
                            format!("line {}: bad coordinate {c:?}", lineno + 1),
                        )
                    })?;
                    if !value.is_finite() {
                        return Err(ImportError::Obj(
                            source_name.to_string(),
                            format!("line {}: non-finite coordinate {c:?}", lineno + 1),
                        ));
                    }
                    p[i] = value;
                }
                // Wavefront OBJ permits an optional homogeneous w after
                // x/y/z. Only a four-value record is unambiguous; longer
                // records are commonly used by vertex-colour extensions.
                if coords.len() == 4 {
                    let w: f32 = coords[3].parse().map_err(|_| {
                        ImportError::Obj(
                            source_name.to_string(),
                            format!(
                                "line {}: bad homogeneous coordinate {:?}",
                                lineno + 1,
                                coords[3]
                            ),
                        )
                    })?;
                    if !w.is_finite() || w == 0.0 {
                        return Err(ImportError::Obj(
                            source_name.to_string(),
                            format!("line {}: invalid homogeneous coordinate {w:?}", lineno + 1),
                        ));
                    }
                    for value in &mut p {
                        *value /= w;
                        if !value.is_finite() {
                            return Err(ImportError::Obj(
                                source_name.to_string(),
                                format!("line {}: non-finite normalized coordinate", lineno + 1),
                            ));
                        }
                    }
                }
                positions.push(p);
                vertex_count += 1;
            }
            "o" | "g" => {
                let name = parts.collect::<Vec<_>>().join(" ");
                if !name.is_empty() {
                    object_names.push(name);
                }
            }
            "mtllib" => {
                mtllib = parts.next().map(|s| s.to_string());
            }
            "usemtl" => {
                let name = parts.collect::<Vec<_>>().join(" ");
                if !name.is_empty() && !material_names.contains(&name) {
                    material_names.push(name);
                }
            }
            "f" => {
                let verts: Vec<&str> = parts.collect();
                if verts.len() < 3 {
                    return Err(ImportError::Obj(
                        source_name.to_string(),
                        format!("line {}: face with {} vertices", lineno + 1, verts.len()),
                    ));
                }
                // Fan triangulation: n-gon -> n-2 triangles.
                triangle_count += verts.len() - 2;
                let mut idx: Vec<u32> = Vec::with_capacity(verts.len());
                for v in &verts {
                    idx.push(resolve(v, vertex_count).map_err(|e| {
                        ImportError::Obj(
                            source_name.to_string(),
                            format!("line {}: {e}", lineno + 1),
                        )
                    })?);
                }
                for k in 1..idx.len() - 1 {
                    triangles.push(idx[0]);
                    triangles.push(idx[k]);
                    triangles.push(idx[k + 1]);
                }
            }
            _ => {}
        }
    }
    // If a .mtl file sits next to the .obj, collect its material names.
    if let (Some(lib), Some(dir)) = (&mtllib, base_dir) {
        let mtl_path = dir.join(lib);
        if let (Ok(canonical_dir), Ok(canonical_mtl)) =
            (dir.canonicalize(), mtl_path.canonicalize())
        {
            if canonical_mtl.starts_with(&canonical_dir) {
                if let Ok(mtl_text) = std::fs::read_to_string(canonical_mtl) {
                    for raw_line in mtl_text.lines() {
                        let line = raw_line.split('#').next().unwrap_or("").trim();
                        let mut fields = line.splitn(2, char::is_whitespace);
                        if fields.next() == Some("newmtl") {
                            let name = fields.next().unwrap_or("").trim().to_string();
                            if !name.is_empty() && !material_names.contains(&name) {
                                material_names.push(name);
                            }
                        }
                    }
                }
            }
        }
    }
    let name = object_names.first().cloned().unwrap_or_else(|| {
        Path::new(source_name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("model")
            .to_string()
    });
    Ok(ImportedModel {
        source_path: source_name.to_string(),
        format: ModelFormat::Obj,
        name,
        mesh_count: if object_names.is_empty() {
            1
        } else {
            object_names.len()
        },
        node_names: object_names,
        material_count: material_names.len(),
        material_names,
        vertex_count,
        triangle_count,
        mesh_info: if positions.is_empty() {
            None
        } else {
            Some(analyze_mesh(&positions, &triangles))
        },
        primitives: if positions.is_empty() {
            Vec::new()
        } else {
            vec![ImportedPrimitive {
                positions: positions.clone(),
                normals: Vec::new(),
                indices: triangles.clone(),
                // OBJ material names are read, but per-face groups are not
                // preserved by this parser yet.
                material_index: None,
                pbr_factors: None,
                tex_coords: Vec::new(),
                metallic_roughness_tex_coords: Vec::new(),
                normal_tex_coords: Vec::new(),
                base_color_texture: None,
                tex_coord_set: 0,
                metallic_roughness_texture: None,
                metallic_roughness_tex_coord_set: 0,
                normal_texture: None,
                normal_tex_coord_set: 0,
                normal_scale: default_normal_scale(),
                alpha_mode: ImportedAlphaMode::Opaque,
                alpha_cutoff: default_alpha_cutoff(),
            }]
        },
        images: Vec::new(),
        textures: Vec::new(),
    })
}

// ---------------------------------------------------------------------------
// FBX (ufbx crate)
// ---------------------------------------------------------------------------

/// Native only: on wasm32 see the stub below.
#[cfg(not(target_family = "wasm"))]
pub fn import_fbx(path: &Path) -> ImportResult<ImportedModel> {
    let scene = ufbx::load_file(
        path.to_str()
            .ok_or_else(|| ImportError::Fbx(path.display().to_string(), "non-UTF8 path".into()))?,
        ufbx::LoadOpts::default(),
    )
    .map_err(|e| ImportError::Fbx(path.display().to_string(), format!("{e:?}")))?;
    from_ufbx_scene(&scene, &path.display().to_string())
}

/// wasm32 stub: the ufbx C library needs libc headers, which do
/// not exist for wasm32-unknown-unknown — FBX files cannot be
/// imported in a web export (GLB / glTF / OBJ still work).
#[cfg(target_family = "wasm")]
pub fn import_fbx(path: &Path) -> ImportResult<ImportedModel> {
    Err(ImportError::Fbx(
        path.display().to_string(),
        "FBX import is not available on this WebAssembly target: the ufbx C library needs a C library"
            .into(),
    ))
}

/// wasm32 stub: see `import_fbx`.
#[cfg(target_family = "wasm")]
pub fn import_fbx_bytes(_bytes: &[u8], source_name: &str) -> ImportResult<ImportedModel> {
    Err(ImportError::Fbx(
        source_name.to_string(),
        "FBX import is not available on this WebAssembly target: the ufbx C library needs a C library"
            .into(),
    ))
}

/// Native only: on wasm32 see the stub below.
#[cfg(not(target_family = "wasm"))]
pub fn import_fbx_bytes(bytes: &[u8], source_name: &str) -> ImportResult<ImportedModel> {
    let scene = ufbx::load_memory(bytes, ufbx::LoadOpts::default())
        .map_err(|e| ImportError::Fbx(source_name.to_string(), format!("{e:?}")))?;
    from_ufbx_scene(&scene, source_name)
}

/// Native only: absent on wasm32.
#[cfg(not(target_family = "wasm"))]
fn from_ufbx_scene(scene: &ufbx::Scene, source_name: &str) -> ImportResult<ImportedModel> {
    let mut vertex_count = 0usize;
    let mut triangle_count = 0usize;
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let mut primitives = Vec::new();
    let mut import_mesh = |mesh: &ufbx::Mesh,
                           transform: Option<&ufbx::Matrix>|
     -> ImportResult<()> {
        let mirrored = transform.is_some_and(|matrix| ufbx::matrix_determinant(matrix) < 0.0);
        vertex_count += mesh.num_vertices;
        triangle_count += mesh.num_triangles;
        if !mesh.vertex_position.exists {
            return Ok(()); // No positions: mesh still counts, but no analysis.
        }
        let base = positions.len() as u32;
        let mut primitive_positions = Vec::with_capacity(mesh.num_vertices);
        for i in 0..mesh.num_vertices {
            let v = &mesh.vertex_position[i];
            let transformed =
                transform.map_or_else(|| *v, |matrix| ufbx::transform_position(matrix, *v));
            let coordinates = [transformed.x, transformed.y, transformed.z];
            if coordinates
                .iter()
                .any(|coordinate| !coordinate.is_finite() || coordinate.abs() > f32::MAX as f64)
            {
                return Err(ImportError::Fbx(
                    source_name.to_string(),
                    format!("transformed vertex {i} has a coordinate outside the finite f32 range"),
                ));
            }
            let position = coordinates.map(|coordinate| coordinate as f32);
            positions.push(position);
            primitive_positions.push(position);
        }
        let mut primitive_indices = Vec::new();
        // Faces are n-gons over vertex_indices; fan-triangulate.
        for face in mesh.faces.iter() {
            let begin = face.index_begin as usize;
            let n = face.num_indices as usize;
            if n < 3 || begin + n > mesh.vertex_indices.len() {
                continue;
            }
            let f0 = mesh.vertex_indices[begin] + base;
            let local_f0 = mesh.vertex_indices[begin];
            for k in 1..n - 1 {
                let mut local_i1 = mesh.vertex_indices[begin + k];
                let mut local_i2 = mesh.vertex_indices[begin + k + 1];
                if mirrored {
                    std::mem::swap(&mut local_i1, &mut local_i2);
                }
                indices.push(f0);
                indices.push(local_i1 + base);
                indices.push(local_i2 + base);
                primitive_indices.push(local_f0);
                primitive_indices.push(local_i1);
                primitive_indices.push(local_i2);
            }
        }
        primitives.push(ImportedPrimitive {
            positions: primitive_positions,
            normals: Vec::new(),
            indices: primitive_indices,
            material_index: None,
            pbr_factors: None,
            tex_coords: Vec::new(),
            metallic_roughness_tex_coords: Vec::new(),
            normal_tex_coords: Vec::new(),
            base_color_texture: None,
            tex_coord_set: 0,
            metallic_roughness_texture: None,
            metallic_roughness_tex_coord_set: 0,
            normal_texture: None,
            normal_tex_coord_set: 0,
            normal_scale: default_normal_scale(),
            alpha_mode: ImportedAlphaMode::Opaque,
            alpha_cutoff: default_alpha_cutoff(),
        });
        Ok(())
    };
    let mut referenced_meshes = HashSet::new();
    for node in scene.nodes.iter() {
        if let Some(mesh) = node.mesh.as_ref() {
            referenced_meshes.insert(mesh.element.element_id);
            import_mesh(mesh.as_ref(), Some(&node.geometry_to_world))?;
        }
    }
    // Preserve support for uninstanced geometry: import it once in identity
    // space, but do not duplicate meshes that already have node instances.
    for mesh in scene.meshes.iter() {
        if !referenced_meshes.contains(&mesh.element.element_id) {
            import_mesh(mesh, None)?;
        }
    }
    drop(import_mesh);
    let node_names: Vec<String> = scene
        .nodes
        .iter()
        .map(|n| n.element.name.to_string())
        .filter(|n| !n.is_empty())
        .collect();
    let name = node_names.first().cloned().unwrap_or_else(|| {
        Path::new(source_name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("model")
            .to_string()
    });
    Ok(ImportedModel {
        source_path: source_name.to_string(),
        format: ModelFormat::Fbx,
        name,
        mesh_count: scene.meshes.len(),
        node_names,
        material_count: scene.materials.len(),
        material_names: scene
            .materials
            .iter()
            .map(|m| m.element.name.to_string())
            .filter(|n| !n.is_empty())
            .collect(),
        vertex_count,
        triangle_count,
        mesh_info: if positions.is_empty() {
            None
        } else {
            Some(analyze_mesh(&positions, &indices))
        },
        primitives,
        images: Vec::new(),
        textures: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::ColliderKind;
    use std::io::Write;

    /// Build a minimal valid GLB (JSON chunk only) in memory.
    fn minimal_glb_bytes() -> Vec<u8> {
        let json = serde_json::json!({
            "asset": {"version": "2.0", "generator": "importers-test"},
            "scene": 0,
            "scenes": [{"nodes": [0], "name": "TestScene"}],
            "nodes": [{"mesh": 0, "name": "CubeNode"}],
            "meshes": [{"name": "Cube", "primitives": [{"attributes": {"POSITION": 0}, "indices": 1, "material": 0}]}],
            "materials": [{"name": "RedMat"}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "max": [1,1,1], "min": [0,0,0]},
                {"bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR"}
            ],
            "bufferViews": [
                {"buffer": 0, "byteLength": 36},
                {"buffer": 0, "byteOffset": 36, "byteLength": 6}
            ],
            "buffers": [{"byteLength": 42}]
        });
        let json_bytes = serde_json::to_vec(&json).unwrap();
        let mut padded = json_bytes;
        while padded.len() % 4 != 0 {
            padded.push(b' ');
        }
        // BIN chunk: 3 float32 positions (36 bytes) + 3 uint16 indices (6 bytes).
        let mut bin: Vec<u8> = Vec::new();
        for v in [0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
        for i in [0u16, 1, 2] {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let total = 12 + 8 + padded.len() as u32 + 8 + bin.len() as u32;
        let mut out = Vec::with_capacity(total as usize);
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&total.to_le_bytes());
        out.extend_from_slice(&(padded.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
        out.extend_from_slice(&padded);
        out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x004E_4942u32.to_le_bytes());
        out.extend_from_slice(&bin);
        out
    }

    fn glb_bytes_with_mode(mode: u32, positions: &[[f32; 3]], indices: &[u16]) -> Vec<u8> {
        let position_bytes = positions.len() * 3 * std::mem::size_of::<f32>();
        let index_bytes = indices.len() * std::mem::size_of::<u16>();
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for position in positions {
            for axis in 0..3 {
                min[axis] = min[axis].min(position[axis]);
                max[axis] = max[axis].max(position[axis]);
            }
        }
        let json = serde_json::json!({
            "asset": {"version": "2.0"},
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1, "mode": mode}]}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": positions.len(), "type": "VEC3", "min": min, "max": max},
                {"bufferView": 1, "componentType": 5123, "count": indices.len(), "type": "SCALAR"}
            ],
            "bufferViews": [
                {"buffer": 0, "byteLength": position_bytes},
                {"buffer": 0, "byteOffset": position_bytes, "byteLength": index_bytes}
            ],
            "buffers": [{"byteLength": position_bytes + index_bytes}]
        });
        let mut json_bytes = serde_json::to_vec(&json).unwrap();
        while json_bytes.len() % 4 != 0 {
            json_bytes.push(b' ');
        }
        let mut bin = Vec::with_capacity(position_bytes + index_bytes + 3);
        for position in positions {
            for value in position {
                bin.extend_from_slice(&value.to_le_bytes());
            }
        }
        for index in indices {
            bin.extend_from_slice(&index.to_le_bytes());
        }
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let total = 12 + 8 + json_bytes.len() as u32 + 8 + bin.len() as u32;
        let mut out = Vec::with_capacity(total as usize);
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&total.to_le_bytes());
        out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
        out.extend_from_slice(&json_bytes);
        out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x004E_4942u32.to_le_bytes());
        out.extend_from_slice(&bin);
        out
    }

    const PNG_GRAY_OPAQUE: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 104, 104, 104, 248,
        15, 0, 5, 132, 2, 128, 140, 205, 102, 38, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    const PNG_WHITE_HALF_ALPHA: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 248, 255, 255, 127,
        3, 0, 9, 124, 3, 126, 78, 187, 27, 93, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];

    fn textured_document_json(
        buffer_uri: Option<&str>,
        buffer_len: usize,
        image_uri: Option<&str>,
        image_view: Option<(usize, usize)>,
        alpha_mode: &str,
        alpha_cutoff: f32,
        normal_texture: Option<(u32, f32)>,
    ) -> Vec<u8> {
        let buffer = match buffer_uri {
            Some(uri) => serde_json::json!({"uri": uri, "byteLength": buffer_len}),
            None => serde_json::json!({"byteLength": buffer_len}),
        };
        let image = match (image_uri, image_view) {
            (Some(uri), _) => serde_json::json!({"uri": uri}),
            (_, Some(_)) => serde_json::json!({"bufferView": 3, "mimeType": "image/png"}),
            _ => panic!("a fixture image URI or buffer view is required"),
        };
        let mut buffer_views = vec![
            serde_json::json!({"buffer": 0, "byteOffset": 0, "byteLength": 36}),
            serde_json::json!({"buffer": 0, "byteOffset": 36, "byteLength": 24}),
            serde_json::json!({"buffer": 0, "byteOffset": 60, "byteLength": 6}),
        ];
        if let Some((offset, length)) = image_view {
            buffer_views.push(serde_json::json!({
                "buffer": 0,
                "byteOffset": offset,
                "byteLength": length
            }));
        }
        let mut material = serde_json::json!({
            "alphaMode": alpha_mode,
            "alphaCutoff": alpha_cutoff,
            "pbrMetallicRoughness": {
                "baseColorFactor": [1.0, 1.0, 1.0, 1.0],
                "baseColorTexture": {"index": 0, "texCoord": 0},
                "metallicFactor": 0.0,
                "roughnessFactor": 1.0
            }
        });
        if let Some((tex_coord, scale)) = normal_texture {
            material["normalTexture"] = serde_json::json!({
                "index": 0,
                "texCoord": tex_coord,
                "scale": scale
            });
        }
        let json = serde_json::json!({
            "asset": {"version": "2.0", "generator": "importers-texture-test"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0}],
            "meshes": [{"primitives": [{
                "attributes": {"POSITION": 0, "TEXCOORD_0": 1},
                "indices": 2,
                "material": 0
            }]}],
            "materials": [material],
            "textures": [{"sampler": 0, "source": 0}],
            "samplers": [{
                "magFilter": 9728,
                "minFilter": 9728,
                "wrapS": 33071,
                "wrapT": 33648
            }],
            "images": [image],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [-2, -2, 0], "max": [2, 2, 0]},
                {"bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC2", "min": [0, 0], "max": [1, 1]},
                {"bufferView": 2, "componentType": 5123, "count": 3, "type": "SCALAR"}
            ],
            "bufferViews": buffer_views,
            "buffers": [buffer]
        });
        serde_json::to_vec(&json).unwrap()
    }

    fn texture_geometry_bytes() -> Vec<u8> {
        let mut bytes = Vec::new();
        for value in [-2.0f32, -2.0, 0.0, 2.0, -2.0, 0.0, 0.0, 2.0, 0.0] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        for value in [0.0f32, 0.0, 1.0, 0.0, 0.5, 1.0] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        for value in [0u16, 1, 2] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes
    }

    fn textured_glb(png: &[u8], alpha_mode: &str, alpha_cutoff: f32) -> Vec<u8> {
        let mut bin = texture_geometry_bytes();
        while bin.len() < 68 {
            bin.push(0);
        }
        let image_offset = bin.len();
        bin.extend_from_slice(png);
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        let json = textured_document_json(
            None,
            bin.len(),
            None,
            Some((image_offset, png.len())),
            alpha_mode,
            alpha_cutoff,
            None,
        );
        let mut json_chunk = json;
        while !json_chunk.len().is_multiple_of(4) {
            json_chunk.push(b' ');
        }
        let total_length = 12 + 8 + json_chunk.len() + 8 + bin.len();
        let mut glb = Vec::with_capacity(total_length);
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total_length as u32).to_le_bytes());
        glb.extend_from_slice(&(json_chunk.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
        glb.extend_from_slice(&json_chunk);
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x004E_4942u32.to_le_bytes());
        glb.extend_from_slice(&bin);
        glb
    }

    fn metallic_roughness_glb() -> Vec<u8> {
        let uv0 = [[0.1f32, 0.2], [0.3, 0.4], [0.5, 0.6]];
        let uv1 = [[0.2f32, 0.3], [0.4, 0.5], [0.6, 0.7]];
        let mut bin = Vec::new();
        for value in [-2.0f32, -2.0, 0.0, 2.0, -2.0, 0.0, 0.0, 2.0, 0.0] {
            bin.extend_from_slice(&value.to_le_bytes());
        }
        for _ in 0..3 {
            for value in [0.70710677f32, 0.70710677, 0.0] {
                bin.extend_from_slice(&value.to_le_bytes());
            }
        }
        for coords in [uv0, uv1] {
            for uv in coords {
                for value in uv {
                    bin.extend_from_slice(&value.to_le_bytes());
                }
            }
        }
        for index in [0u16, 1, 2] {
            bin.extend_from_slice(&index.to_le_bytes());
        }
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        let image_offset = bin.len();
        bin.extend_from_slice(PNG_GRAY_OPAQUE);
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        let json = serde_json::json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0, "scale": [2.0, 1.0, 1.0]}],
            "meshes": [{"primitives": [{
                "attributes": {"POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2, "TEXCOORD_1": 3},
                "indices": 4,
                "material": 0
            }]}],
            "materials": [{
                "normalTexture": {"index": 0, "texCoord": 0, "scale": 0.35},
                "pbrMetallicRoughness": {
                    "metallicFactor": 0.8,
                    "roughnessFactor": 0.4,
                    "metallicRoughnessTexture": {"index": 0, "texCoord": 1}
                }
            }],
            "textures": [{"source": 0}],
            "images": [{"bufferView": 5, "mimeType": "image/png"}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [-2.0, -2.0, 0.0], "max": [2.0, 2.0, 0.0]},
                {"bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC3"},
                {"bufferView": 2, "componentType": 5126, "count": 3, "type": "VEC2"},
                {"bufferView": 3, "componentType": 5126, "count": 3, "type": "VEC2"},
                {"bufferView": 4, "componentType": 5123, "count": 3, "type": "SCALAR"}
            ],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": 36},
                {"buffer": 0, "byteOffset": 36, "byteLength": 36},
                {"buffer": 0, "byteOffset": 72, "byteLength": 24},
                {"buffer": 0, "byteOffset": 96, "byteLength": 24},
                {"buffer": 0, "byteOffset": 120, "byteLength": 6},
                {"buffer": 0, "byteOffset": image_offset, "byteLength": PNG_GRAY_OPAQUE.len()}
            ],
            "buffers": [{"byteLength": bin.len()}]
        });
        let mut json_chunk = serde_json::to_vec(&json).unwrap();
        while !json_chunk.len().is_multiple_of(4) {
            json_chunk.push(b' ');
        }
        let total = 12 + 8 + json_chunk.len() + 8 + bin.len();
        let mut glb = Vec::with_capacity(total);
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total as u32).to_le_bytes());
        glb.extend_from_slice(&(json_chunk.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
        glb.extend_from_slice(&json_chunk);
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x004E_4942u32.to_le_bytes());
        glb.extend_from_slice(&bin);
        glb
    }

    fn write_temp(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path =
            std::env::temp_dir().join(format!("importers-test-{}-{}", std::process::id(), name));
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(bytes).unwrap();
        path
    }

    #[test]
    fn gltf_parses_minimal_real_glb_fixture() {
        let bytes = minimal_glb_bytes();
        let m = import_glb_bytes(&bytes, "cube.glb").expect("minimal GLB must parse");
        assert_eq!(m.format, ModelFormat::Glb);
        assert_eq!(m.mesh_count, 1);
        assert_eq!(m.node_names, vec!["CubeNode"]);
        assert_eq!(m.material_count, 1);
        assert_eq!(m.material_names, vec!["RedMat"]);
        assert_eq!(m.vertex_count, 3);
        assert_eq!(m.triangle_count, 1);
        assert_eq!(m.name, "TestScene");
        assert_eq!(m.primitives.len(), 1);
        assert_eq!(
            m.primitives[0].positions,
            vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]
        );
        assert_eq!(m.primitives[0].indices, vec![0, 1, 2]);
        assert_eq!(m.primitives[0].material_index, Some(0));
    }

    #[test]
    fn glb_imports_embedded_image_uvs_texture_sampler_and_alpha_mask_metadata() {
        let model = import_glb_bytes(
            &textured_glb(PNG_GRAY_OPAQUE, "MASK", 0.25),
            "textured-mask.glb",
        )
        .expect("embedded-texture GLB should import");

        assert_eq!(model.images.len(), 1);
        assert_eq!(model.images[0].width, 1);
        assert_eq!(model.images[0].height, 1);
        assert_eq!(model.images[0].rgba8, [128, 128, 128, 255]);
        assert_eq!(model.textures.len(), 1);
        assert_eq!(model.textures[0].image_index, 0);
        assert_eq!(
            model.textures[0].sampler,
            ImportedSampler {
                wrap_s: ImportedWrapMode::ClampToEdge,
                wrap_t: ImportedWrapMode::MirroredRepeat,
                mag_filter: ImportedFilterMode::Nearest,
                min_filter: ImportedFilterMode::Nearest,
            }
        );
        let primitive = &model.primitives[0];
        assert_eq!(primitive.tex_coords, [[0.0, 0.0], [1.0, 0.0], [0.5, 1.0]]);
        assert_eq!(primitive.base_color_texture, Some(0));
        assert_eq!(primitive.tex_coord_set, 0);
        assert_eq!(primitive.alpha_mode, ImportedAlphaMode::Mask);
        assert_eq!(primitive.alpha_cutoff, 0.25);
    }

    #[test]
    fn glb_imports_material_maps_with_independent_uv_sets_and_transformed_normals() {
        let model = import_glb_bytes(&metallic_roughness_glb(), "metallic-roughness.glb")
            .expect("metallic-roughness-textured GLB should import");
        let primitive = &model.primitives[0];

        assert_eq!(primitive.base_color_texture, None);
        assert!(primitive.tex_coords.is_empty());
        assert_eq!(primitive.metallic_roughness_texture, Some(0));
        assert_eq!(primitive.metallic_roughness_tex_coord_set, 1);
        assert_eq!(
            primitive.metallic_roughness_tex_coords,
            [[0.2, 0.3], [0.4, 0.5], [0.6, 0.7]]
        );
        assert_eq!(primitive.normal_texture, Some(0));
        assert_eq!(primitive.normal_tex_coord_set, 0);
        assert_eq!(
            primitive.normal_tex_coords,
            [[0.1, 0.2], [0.3, 0.4], [0.5, 0.6]]
        );
        assert!((primitive.normal_scale - 0.35).abs() < 1.0e-6);
        assert_eq!(primitive.normals.len(), 3);
        for normal in &primitive.normals {
            assert!((normal[0] - 0.4472136).abs() < 1.0e-5);
            assert!((normal[1] - 0.8944272).abs() < 1.0e-5);
            assert!(normal[2].abs() < 1.0e-6);
        }
    }

    #[test]
    fn raw_gltf_bytes_import_embedded_data_uri_buffers() {
        let json = serde_json::json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0], "name": "DataUriScene"}],
            "nodes": [{"mesh": 0, "name": "TriangleNode"}],
            "meshes": [{"name": "Triangle", "primitives": [{"attributes": {"POSITION": 0}}]}],
            "accessors": [{"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0, 0, 0], "max": [1, 1, 0]}],
            "bufferViews": [{"buffer": 0, "byteLength": 36}],
            "buffers": [{"byteLength": 36, "uri": "data:application/octet-stream;base64,AAAAAAAAAAAAAAAAAACAPwAAAAAAAAAAAAAAAAAAgD8AAAAA"}]
        });
        let bytes = serde_json::to_vec(&json).unwrap();

        let model = import_bytes(&bytes, "gltf", "triangle.gltf")
            .expect("JSON glTF with embedded vertex data should import");
        assert_eq!(model.format, ModelFormat::Gltf);
        assert_eq!(model.name, "DataUriScene");
        assert_eq!(model.node_names, vec!["TriangleNode"]);
        assert_eq!(model.vertex_count, 3);
        assert_eq!(model.triangle_count, 1);
        assert!(model.mesh_info.is_some());
    }

    #[test]
    fn gltf_bakes_nested_node_transforms_and_mirrored_instances() {
        let json = serde_json::json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0, 2], "name": "TransformedScene"}],
            "nodes": [
                {"translation": [10, 0, 0], "rotation": [0, 0, 1, 0], "scale": [2, 3, 1], "children": [1]},
                {"translation": [0, 2, 0], "mesh": 0},
                {"translation": [0, 0, 3], "scale": [-1, 1, 1], "mesh": 0}
            ],
            "materials": [{"pbrMetallicRoughness": {"baseColorFactor": [0.2, 0.4, 0.8, 1.0], "metallicFactor": 0.25, "roughnessFactor": 0.6}}],
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "material": 0}]}],
            "accessors": [{"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0, 0, 0], "max": [1, 1, 0]}],
            "bufferViews": [{"buffer": 0, "byteLength": 36}],
            "buffers": [{"byteLength": 36, "uri": "data:application/octet-stream;base64,AAAAAAAAAAAAAAAAAACAPwAAAAAAAAAAAAAAAAAAgD8AAAAA"}]
        });
        let bytes = serde_json::to_vec(&json).unwrap();
        let model = import_gltf_bytes(&bytes, "transformed.gltf").unwrap();

        assert_eq!(model.mesh_count, 1);
        assert_eq!(model.vertex_count, 6);
        assert_eq!(model.triangle_count, 2);
        assert_eq!(model.primitives.len(), 2);
        assert_eq!(
            model.primitives[0].positions,
            vec![[10.0, -6.0, 0.0], [8.0, -6.0, 0.0], [10.0, -9.0, 0.0]]
        );
        assert_eq!(model.primitives[0].indices, vec![0, 1, 2]);
        assert_eq!(
            model.primitives[0].pbr_factors,
            Some(ImportedPbrFactors {
                base_color_factor: [0.2, 0.4, 0.8, 1.0],
                metallic_factor: 0.25,
                roughness_factor: 0.6,
            })
        );
        assert_eq!(
            model.primitives[1].positions,
            vec![[0.0, 0.0, 3.0], [-1.0, 0.0, 3.0], [0.0, 1.0, 3.0]]
        );
        assert_eq!(model.primitives[1].indices, vec![0, 2, 1]);
    }

    #[test]
    fn gltf_rejects_finite_nested_transforms_that_overflow_when_composed() {
        let json = serde_json::json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [
                {"scale": [1e20, 1e20, 1e20], "children": [1]},
                {"scale": [1e20, 1e20, 1e20], "mesh": 0}
            ],
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}],
            "accessors": [{"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0, 0, 0], "max": [1, 1, 0]}],
            "bufferViews": [{"buffer": 0, "byteLength": 36}],
            "buffers": [{"byteLength": 36, "uri": "data:application/octet-stream;base64,AAAAAAAAAAAAAAAAAACAPwAAAAAAAAAAAAAAAAAAgD8AAAAA"}]
        });
        let bytes = serde_json::to_vec(&json).unwrap();

        let result = import_gltf_bytes(&bytes, "overflow.gltf");
        assert!(
            matches!(&result, Err(ImportError::Gltf(_, message)) if message.contains("non-finite")),
            "expected a non-finite transform error, got {result:?}"
        );
    }

    #[test]
    fn external_gltf_buffer_paths_resolve_relative_uris_and_skip_data_uris() {
        let json = serde_json::json!({
            "asset": {"version": "2.0"},
            "buffers": [
                {"byteLength": 4, "uri": "mesh%20data.bin"},
                {"byteLength": 4, "uri": "data:application/octet-stream;base64,AAAAAA=="}
            ]
        });
        let bytes = serde_json::to_vec(&json).unwrap();
        let paths = external_gltf_buffer_paths(Path::new("models/scene.gltf"), &bytes).unwrap();

        assert_eq!(
            paths,
            vec![std::path::PathBuf::from("models/mesh data.bin")]
        );
    }

    #[test]
    fn gltf_imports_external_image_sidecar_and_reports_its_resolved_path() {
        let dir = std::env::temp_dir().join(format!("importers-texture-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let binary = texture_geometry_bytes();
        let json = textured_document_json(
            Some("mesh.bin"),
            binary.len(),
            Some("pixel%20texture.png"),
            None,
            "BLEND",
            0.5,
            None,
        );
        let document_path = dir.join("scene.gltf");
        std::fs::write(&document_path, &json).unwrap();
        std::fs::write(dir.join("mesh.bin"), &binary).unwrap();
        std::fs::write(dir.join("pixel texture.png"), PNG_WHITE_HALF_ALPHA).unwrap();

        let image_paths = external_gltf_image_paths(&document_path, &json).unwrap();
        assert_eq!(image_paths, vec![dir.join("pixel texture.png")]);
        assert_eq!(
            external_gltf_buffer_paths(&document_path, &json).unwrap(),
            vec![dir.join("mesh.bin")]
        );
        let model = import_gltf(&document_path).expect("external-image glTF should import");
        assert_eq!(model.images[0].rgba8, [255, 255, 255, 128]);
        assert_eq!(model.textures[0].image_index, 0);
        assert_eq!(model.primitives[0].tex_coords.len(), 3);
        assert_eq!(model.primitives[0].base_color_texture, Some(0));
        assert_eq!(model.primitives[0].alpha_mode, ImportedAlphaMode::Blend);
        assert_eq!(model.primitives[0].alpha_cutoff, 0.5);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn external_gltf_image_paths_resolve_localhost_file_uris() {
        let image_path = std::env::temp_dir().join(format!(
            "importers-localhost-image-{} pixel.png",
            std::process::id()
        ));
        let path_text = image_path.to_string_lossy().replace('\\', "/");
        let uri_path = if path_text.starts_with('/') {
            path_text
        } else {
            format!("/{path_text}")
        };
        let uri = format!("file://localhost{}", uri_path.replace(' ', "%20"));
        let json = serde_json::json!({
            "asset": {"version": "2.0"},
            "images": [{"uri": uri}]
        });
        let paths =
            external_gltf_image_paths(Path::new("scene.gltf"), &serde_json::to_vec(&json).unwrap())
                .unwrap();

        assert_eq!(paths, vec![image_path]);
    }

    #[test]
    fn raw_gltf_bytes_report_unresolved_external_buffers() {
        let json = serde_json::json!({
            "asset": {"version": "2.0"},
            "buffers": [{"byteLength": 36, "uri": "triangle.bin"}]
        });
        let bytes = serde_json::to_vec(&json).unwrap();

        assert!(matches!(
            import_bytes(&bytes, "gltf", "triangle.gltf"),
            Err(ImportError::Gltf(source, message))
                if source == "triangle.gltf" && !message.is_empty()
        ));
    }

    #[test]
    fn gltf_primitive_modes_are_interpreted_as_triangle_lists_strips_fans_or_lines() {
        let positions = [
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [1.0, 1.0, 0.0],
        ];
        let indices = [0, 1, 2, 3];

        for mode in [5, 6] {
            let bytes = glb_bytes_with_mode(mode, &positions, &indices);
            let model = import_glb_bytes(&bytes, "two-triangles.glb").unwrap();
            assert_eq!(model.triangle_count, 2, "mode {mode}");
            assert_eq!(model.mesh_info.unwrap().triangle_count, 2, "mode {mode}");
            assert_eq!(model.primitives.len(), 1);
            let expected = if mode == 5 {
                vec![0, 1, 2, 2, 1, 3]
            } else {
                vec![0, 1, 2, 0, 2, 3]
            };
            assert_eq!(model.primitives[0].indices, expected, "mode {mode}");
        }

        let lines = glb_bytes_with_mode(1, &positions, &indices);
        let model = import_glb_bytes(&lines, "lines.glb").unwrap();
        assert_eq!(model.triangle_count, 0);
        assert_eq!(model.mesh_info.unwrap().triangle_count, 0);
        assert!(model.primitives[0].indices.is_empty());
    }

    #[test]
    fn gltf_rejects_garbage_bytes() {
        assert!(import_glb_bytes(b"this is not a glb", "bad.glb").is_err());
        assert!(import_glb_bytes(b"", "empty.glb").is_err());
    }

    #[test]
    fn glb_fixture_file_round_trips_via_import_file() {
        let path = write_temp("cube.glb", &minimal_glb_bytes());
        let m = import_file(&path).expect("import_file(.glb) must work");
        assert_eq!(m.mesh_count, 1);
        assert_eq!(m.vertex_count, 3);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn parses_real_goblin_glb_from_dataset() {
        // Real asset-000002 "Goblin" (enemies), downloaded from the
        // ccore/ThreeJS-3D-GLB-Assets dataset via the datasets-server
        // cached-assets URL on 2026-11-27 (177,628 bytes).
        let bytes = include_bytes!("../tests/fixtures/goblin.glb");
        assert_eq!(&bytes[0..4], b"glTF");
        let m = import_glb_bytes(bytes, "goblin.glb").expect("real Goblin GLB must parse");
        assert_eq!(m.format, ModelFormat::Glb);
        assert!(m.mesh_count >= 1, "Goblin must have at least one mesh");
        assert!(m.vertex_count > 0);
        assert!(m.triangle_count > 0);
    }

    #[test]
    fn parses_real_three_js_exported_glb() {
        // GLB produced by the glb-tab headless step (node + three r187,
        // scripts/export_glb.mjs) from a createScene(THREE) box module.
        // Proves the RAG code-gen output format round-trips into importers.
        let bytes = include_bytes!("../tests/fixtures/three_exported_cube.glb");
        let m = import_glb_bytes(bytes, "three_exported_cube.glb")
            .expect("three-exported GLB must parse");
        assert_eq!(m.mesh_count, 1);
        assert_eq!(m.node_names, vec!["TestCube"]);
        assert!(m.vertex_count > 0);
        assert!(m.triangle_count > 0);
    }

    const OBJ_FIXTURE: &str = "\
# test cube (two triangles = one quad)
mtllib cube.mtl
o Cube
v 0 0 0
v 1 0 0
v 1 1 0
v 0 1 0
vt 0 0
vt 1 0
vn 0 0 1
usemtl RedMat
f 1/1/1 2/2/1 3/2/1
f 1/1/1 3/2/1 4/1/1
";

    #[test]
    fn obj_parser_parses_real_obj_fixture() {
        let m =
            parse_obj_bytes(OBJ_FIXTURE.as_bytes(), "cube.obj").expect("OBJ fixture must parse");
        assert_eq!(m.format, ModelFormat::Obj);
        assert_eq!(m.vertex_count, 4);
        assert_eq!(m.triangle_count, 2);
        assert_eq!(m.node_names, vec!["Cube"]);
        assert_eq!(m.material_names, vec!["RedMat"]);
        assert_eq!(m.material_count, 1);
        assert_eq!(m.primitives.len(), 1);
        assert_eq!(m.primitives[0].positions.len(), 4);
        assert_eq!(m.primitives[0].indices, vec![0, 1, 2, 0, 2, 3]);
        assert_eq!(m.primitives[0].material_index, None);
    }

    #[test]
    fn obj_parser_divides_homogeneous_vertices_by_w() {
        let obj = "v 2 4 6 2\nv 2 0 0 2\nv 0 2 0 2\nf 1 2 3\n";
        let model = parse_obj_bytes(obj.as_bytes(), "homogeneous.obj").unwrap();
        assert_eq!(
            model.primitives[0].positions,
            vec![[1.0, 2.0, 3.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]
        );
    }

    #[test]
    fn obj_parser_rejects_invalid_homogeneous_coordinate() {
        for w in ["0", "NaN", "inf"] {
            let obj = format!("v 1 0 0 {w}\nv 0 1 0 1\nv 0 0 1 1\nf 1 2 3\n");
            let error = parse_obj_bytes(obj.as_bytes(), "invalid-w.obj").unwrap_err();
            assert!(
                error.to_string().contains("homogeneous coordinate"),
                "unexpected error for w={w}: {error}"
            );
        }
    }

    #[test]
    fn imported_model_without_geometry_field_deserializes_as_legacy_data() {
        let model = parse_obj_bytes(OBJ_FIXTURE.as_bytes(), "cube.obj").unwrap();
        let mut value = serde_json::to_value(model).unwrap();
        value.as_object_mut().unwrap().remove("primitives");
        let restored: ImportedModel = serde_json::from_value(value).unwrap();
        assert!(restored.primitives.is_empty());
        assert!(restored.images.is_empty());
        assert!(restored.textures.is_empty());
    }

    #[test]
    fn imported_primitive_without_pbr_factors_deserializes_as_legacy_data() {
        let value = serde_json::json!({
            "positions": [[0.0, 0.0, 0.0]],
            "indices": [],
            "material_index": null
        });
        let primitive: ImportedPrimitive = serde_json::from_value(value).unwrap();
        assert_eq!(primitive.pbr_factors, None);
        assert!(primitive.tex_coords.is_empty());
        assert_eq!(primitive.base_color_texture, None);
        assert_eq!(primitive.alpha_mode, ImportedAlphaMode::Opaque);
        assert_eq!(primitive.alpha_cutoff, 0.5);
    }

    #[test]
    fn obj_parser_handles_ngon_and_negative_forms() {
        let obj = "v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nv 0.5 0.5 1\nf 1 2 3 4\nf 1//1 2//1 5//1\n";
        // Second face references a missing vn; parser counts faces only.
        let m = parse_obj_bytes(obj.as_bytes(), "ngon.obj").unwrap();
        assert_eq!(m.vertex_count, 5);
        assert_eq!(m.triangle_count, 3); // quad -> 2 tris, tri -> 1
    }

    #[test]
    fn obj_parser_rejects_non_finite_coordinates() {
        for value in ["NaN", "inf", "-inf"] {
            let obj = format!("v {value} 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n");
            let err = parse_obj_bytes(obj.as_bytes(), "non-finite.obj").unwrap_err();
            assert!(
                err.to_string().contains("non-finite coordinate"),
                "unexpected error for {value}: {err}"
            );
        }
    }

    #[test]
    fn obj_parser_accepts_trailing_comments() {
        let obj = "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3 # triangle\n";
        let model = parse_obj_bytes(obj.as_bytes(), "comment.obj").unwrap();
        assert_eq!(model.triangle_count, 1);
    }

    #[test]
    fn obj_with_mtl_file_reads_material_names() {
        let dir = std::env::temp_dir().join(format!("importers-obj-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("a.mtl"),
            "newmtl Wood # oak finish\n# standalone comment\nnewmtl Iron\nnewmtlInvalid\n",
        )
        .unwrap();
        let obj = "mtllib a.mtl\no Box\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n";
        let path = dir.join("a.obj");
        std::fs::write(&path, obj).unwrap();
        let m = import_obj(&path).unwrap();
        assert_eq!(m.material_names, vec!["Wood", "Iron"]);
        assert_eq!(m.material_count, 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn obj_material_library_cannot_escape_source_directory() {
        let root =
            std::env::temp_dir().join(format!("importers-obj-escape-{}", std::process::id()));
        let source_dir = root.join("models");
        std::fs::create_dir_all(&source_dir).unwrap();
        std::fs::write(root.join("outside.mtl"), "newmtl LOCAL_SECRET\n").unwrap();
        let obj = "mtllib ../outside.mtl\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n";
        let path = source_dir.join("model.obj");
        std::fs::write(&path, obj).unwrap();

        let imported = import_obj(&path).unwrap();
        assert!(imported.material_names.is_empty());
        // Raw-byte imports never resolve external files, regardless of
        // the caller-supplied source name.
        let raw = parse_obj_bytes(obj.as_bytes(), &path.display().to_string()).unwrap();
        assert!(raw.material_names.is_empty());

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn fbx_rejects_garbage_bytes_honestly() {
        // ufbx must fail on non-FBX input, not invent a model.
        let err = import_fbx_bytes(b"definitely not an fbx file", "bad.fbx");
        assert!(err.is_err(), "garbage must not parse as FBX");
    }

    #[test]
    fn fbx_rejects_finite_coordinates_outside_f32_range() {
        let fixture = include_str!("../tests/fixtures/translated_mesh_instances.fbx");
        let oversized = fixture.replace(
            "Vertices: *9 { a: 0,0,0,1,0,0,0,1,0 }",
            "Vertices: *9 { a: 0,0,0,3.5e38,0,0,0,1,0 }",
        );
        assert_ne!(
            oversized, fixture,
            "the regression must alter the vertex data"
        );

        let result = import_fbx_bytes(oversized.as_bytes(), "oversized-coordinate.fbx");

        assert!(
            matches!(result, Err(ImportError::Fbx(_, _))),
            "finite source coordinates outside f32 range must be rejected, got {result:?}"
        );
    }

    #[test]
    fn fbx_import_bakes_each_mesh_instance_transform() {
        let model = import_fbx_bytes(
            include_bytes!("../tests/fixtures/translated_mesh_instances.fbx"),
            "translated_mesh_instances.fbx",
        )
        .expect("minimal translated FBX fixture must parse");
        assert_eq!(model.mesh_count, 1, "one unique mesh definition");
        assert_eq!(
            model.vertex_count, 9,
            "all three mesh instances are emitted"
        );
        assert_eq!(
            model.triangle_count, 3,
            "all three instance triangles are counted"
        );
        assert_eq!(model.primitives.len(), 3);

        let mut instances = model
            .primitives
            .iter()
            .map(|primitive| primitive.positions.clone())
            .collect::<Vec<_>>();
        instances.sort_by(|a, b| a[0][0].total_cmp(&b[0][0]));
        assert_eq!(
            instances,
            vec![
                vec![[10.0, 0.0, 0.0], [11.0, 0.0, 0.0], [10.0, 1.0, 0.0]],
                vec![[20.0, 0.0, 0.0], [21.0, 0.0, 0.0], [20.0, 1.0, 0.0]],
                vec![[30.0, 0.0, 0.0], [29.0, 0.0, 0.0], [30.0, 1.0, 0.0]],
            ]
        );
        let mirrored = model
            .primitives
            .iter()
            .find(|primitive| primitive.positions[0][0] == 30.0)
            .unwrap();
        assert_eq!(mirrored.indices, vec![0, 2, 1]);
    }

    #[test]
    fn unsupported_extension_is_an_error() {
        let p = std::path::Path::new("model.blend");
        assert!(matches!(import_file(p), Err(ImportError::Unsupported(_))));
    }

    #[test]
    fn imported_model_converts_to_game_object() {
        let m = parse_obj_bytes(OBJ_FIXTURE.as_bytes(), "models/cube.obj").unwrap();
        let obj = m.to_game_object("obj-cube");
        assert_eq!(obj.id, "obj-cube");
        assert_eq!(obj.name, "Cube");
        assert_eq!(obj.kind, ObjectKind::Model3d);
        assert_eq!(obj.asset.as_deref(), Some("models/cube.obj"));
    }

    // --- MeshInfo tests (scope addition 2026-11-27) ---

    /// Axis-aligned box prism, outward-wound (verified by hand:
    /// bottom -y, top +y, front -z, back +z, left -x, right +x).
    fn box_prism(w: f32, h: f32, d: f32) -> (Vec<[f32; 3]>, Vec<u32>) {
        let p = vec![
            [0.0, 0.0, 0.0],
            [w, 0.0, 0.0],
            [w, h, 0.0],
            [0.0, h, 0.0],
            [0.0, 0.0, d],
            [w, 0.0, d],
            [w, h, d],
            [0.0, h, d],
        ];
        let idx = vec![
            0, 1, 5, 0, 5, 4, // bottom
            3, 7, 6, 3, 6, 2, // top
            0, 3, 2, 0, 2, 1, // front
            4, 5, 6, 4, 6, 7, // back
            0, 4, 7, 0, 7, 3, // left
            1, 2, 6, 1, 6, 5, // right
        ];
        (p, idx)
    }

    /// L-shaped prism (footprint (0,0),(2,0),(2,1),(1,1),(1,2),(0,2),
    /// extruded z 0..1). Concave: the notch at (1..2, 1..2) is missing.
    fn l_prism() -> (Vec<[f32; 3]>, Vec<u32>) {
        let foot = [
            [0.0, 0.0],
            [2.0, 0.0],
            [2.0, 1.0],
            [1.0, 1.0],
            [1.0, 2.0],
            [0.0, 2.0],
        ];
        let mut p: Vec<[f32; 3]> = Vec::new();
        for [x, y] in foot {
            p.push([x, y, 0.0]);
        }
        for [x, y] in foot {
            p.push([x, y, 1.0]);
        }
        let mut idx: Vec<u32> = Vec::new();
        // Bottom cap (z=0, normal -z): fan reversed.
        for k in 1..5 {
            idx.extend([0, (k + 1) as u32, k as u32]);
        }
        // Top cap (z=1, normal +z): fan forward.
        for k in 1..5 {
            idx.extend([6, (6 + k) as u32, (6 + k + 1) as u32]);
        }
        // Sides: outward quads per footprint edge.
        for e in 0..6 {
            let a = e as u32;
            let b = ((e + 1) % 6) as u32;
            idx.extend([a, b, b + 6, a, b + 6, a + 6]);
        }
        (p, idx)
    }

    /// n x n grid heightfield, y = 0.1 * (x^2 + z^2). Unique (x, z).
    fn grid_heightfield(n: usize) -> (Vec<[f32; 3]>, Vec<u32>) {
        let mut p = Vec::new();
        for z in 0..n {
            for x in 0..n {
                p.push([x as f32, 0.1 * ((x * x + z * z) as f32), z as f32]);
            }
        }
        let mut idx = Vec::new();
        for z in 0..n - 1 {
            for x in 0..n - 1 {
                let a = (z * n + x) as u32;
                let b = a + 1;
                let c = a + n as u32;
                let d = c + 1;
                idx.extend([a, c, d, a, d, b]);
            }
        }
        (p, idx)
    }

    #[test]
    fn mesh_info_box_prism_is_convex() {
        let (p, idx) = box_prism(2.0, 1.0, 1.5);
        let m = analyze_mesh(&p, &idx);
        assert_eq!(m.vertex_count, 8);
        assert_eq!(m.triangle_count, 12);
        assert_eq!(m.extents, [2.0, 1.0, 1.5]);
        assert!(m.is_convex, "a box is convex");
        assert!(!m.is_terrain);
        assert_eq!(
            pick_collider(ObjectKind::Model3d, Some(&m), false),
            ColliderKind::Box
        );
        assert_eq!(
            pick_collider(ObjectKind::Model3d, Some(&m), true),
            ColliderKind::Box
        );
    }

    #[test]
    fn mesh_info_l_prism_is_concave() {
        let (p, idx) = l_prism();
        let m = analyze_mesh(&p, &idx);
        assert_eq!(m.vertex_count, 12);
        // 4 bottom-cap + 4 top-cap + 6 sides x 2 tris = 20.
        assert_eq!(m.triangle_count, 20);
        assert_eq!(m.extents, [2.0, 2.0, 1.0]);
        assert!(!m.is_convex, "the notched L-prism must test concave");
        assert!(!m.is_terrain);
        assert_eq!(
            pick_collider(ObjectKind::Model3d, Some(&m), true),
            ColliderKind::Trimesh,
            "static concave -> Trimesh"
        );
        assert_eq!(
            pick_collider(ObjectKind::Model3d, Some(&m), false),
            ColliderKind::ConvexHull,
            "dynamic concave -> ConvexHull, never Trimesh"
        );
    }

    #[test]
    fn mesh_info_small_scaled_l_prism_stays_concave_and_avoids_box() {
        let (mut p, idx) = l_prism();
        for vertex in &mut p {
            vertex[0] *= 0.001;
            vertex[1] *= 0.001;
            vertex[2] *= 0.004;
        }
        let m = analyze_mesh(&p, &idx);
        assert_eq!(m.extents, [0.002, 0.002, 0.004]);
        assert!(!m.is_convex, "scaled notched L-prism must remain concave");
        assert_ne!(
            pick_collider(ObjectKind::Model3d, Some(&m), false),
            ColliderKind::Box,
            "a concave mesh must not be classified for a Box collider"
        );
        assert_eq!(
            pick_collider(ObjectKind::Model3d, Some(&m), false),
            ColliderKind::ConvexHull
        );
    }

    #[test]
    fn mesh_info_grid_is_terrain() {
        let (p, idx) = grid_heightfield(5);
        let m = analyze_mesh(&p, &idx);
        assert_eq!(m.vertex_count, 25);
        assert_eq!(m.triangle_count, 32);
        assert!(m.is_terrain, "a 5x5 heightfield grid must flag terrain");
        assert!(!m.is_convex, "a bumpy grid is not convex");
        assert_eq!(
            pick_collider(ObjectKind::Model3d, Some(&m), true),
            ColliderKind::Heightfield
        );
    }

    #[test]
    fn mesh_info_tall_box_picks_capsule() {
        let (p, idx) = box_prism(0.6, 1.8, 0.6);
        let m = analyze_mesh(&p, &idx);
        assert!(m.is_convex);
        assert_eq!(
            pick_collider(ObjectKind::Model3d, Some(&m), false),
            ColliderKind::Capsule,
            "tall narrow mesh (character-like) -> Capsule"
        );
    }

    #[test]
    fn mesh_info_cube_picks_sphere() {
        let (p, idx) = box_prism(1.0, 1.05, 0.95);
        let m = analyze_mesh(&p, &idx);
        assert_eq!(
            pick_collider(ObjectKind::Model3d, Some(&m), false),
            ColliderKind::Sphere,
            "near-spherical extents (min/max 0.905 > 0.8) -> Sphere"
        );
    }

    #[test]
    fn mesh_info_empty_is_safe() {
        let m = analyze_mesh(&[], &[]);
        assert_eq!(m.vertex_count, 0);
        assert_eq!(m.triangle_count, 0);
        assert_eq!(m.extents, [0.0, 0.0, 0.0]);
        assert!(!m.is_convex);
        assert!(!m.is_terrain);
        // A model with no positions picks the safe Box fallback.
        let model = parse_obj_bytes(b"o Empty\n", "empty.obj").unwrap();
        assert!(model.mesh_info.is_none());
        let obj = model.to_game_object("obj-empty");
        assert_eq!(obj.auto_collider.picked, Some(ColliderKind::Box));
        assert_eq!(obj.physics.shape, engine_core::Shape::Box);
    }

    #[test]
    fn glb_minimal_fixture_mesh_info() {
        let m = import_glb_bytes(&minimal_glb_bytes(), "cube.glb").unwrap();
        let info = m
            .mesh_info
            .as_ref()
            .expect("minimal GLB must have mesh_info");
        assert_eq!(info.vertex_count, 3);
        assert_eq!(info.triangle_count, 1);
        assert_eq!(info.extents, [1.0, 1.0, 0.0]);
        // A single triangle passes the convexity test vacuously
        // (documented limitation: degenerate/flat cases).
        assert!(info.is_convex);
        assert!(!info.is_terrain);
    }

    #[test]
    fn three_exported_cube_mesh_info() {
        let bytes = include_bytes!("../tests/fixtures/three_exported_cube.glb");
        let m = import_glb_bytes(bytes, "three_exported_cube.glb").unwrap();
        let info = m.mesh_info.as_ref().expect("cube GLB must have mesh_info");
        println!("three_exported_cube mesh_info: {:?}", info);
        assert_eq!(info.vertex_count, 24, "three BoxGeometry has 24 verts");
        assert_eq!(info.triangle_count, 12);
        assert_eq!(info.extents, [1.0, 1.0, 1.0]);
        assert!(info.is_convex, "a box is convex");
        assert!(!info.is_terrain);
        // NOTE: pick_collider's near-spherical rule fires first — a perfect
        // 1x1x1 cube has min/max extents 1.0 > 0.8, so it picks Sphere, not
        // Box. That is engine-core's rule (its own test picks Sphere for
        // [1.0, 1.05, 0.95]); the Box pick is covered by
        // mesh_info_box_prism_is_convex ([2, 1, 1.5]).
        let obj = m.to_game_object("obj-cube");
        assert_eq!(obj.auto_collider.picked, Some(ColliderKind::Sphere));
        assert_eq!(obj.physics.shape, engine_core::Shape::Sphere);
    }

    #[test]
    fn goblin_mesh_info_on_real_fixture() {
        let bytes = include_bytes!("../tests/fixtures/goblin.glb");
        let m = import_glb_bytes(bytes, "goblin.glb").unwrap();
        let info = m
            .mesh_info
            .as_ref()
            .expect("Goblin GLB must have mesh_info");
        println!("goblin mesh_info: {:?}", info);
        assert!(info.vertex_count > 0);
        assert!(info.triangle_count > 0);
        assert!(
            info.extents.iter().all(|&e| e > 0.0),
            "Goblin extents must be positive, got {:?}",
            info.extents
        );
        assert!(!info.is_terrain, "a goblin is not a heightfield");
        let obj = m.to_game_object("obj-goblin");
        assert!(obj.auto_collider.picked.is_some());
        // Static vs dynamic picks must differ exactly when the mesh is
        // concave (Trimesh static, ConvexHull dynamic).
        let obj_static = m.to_game_object_with_static("obj-goblin-static", true);
        if info.is_convex {
            assert_eq!(obj.auto_collider.picked, obj_static.auto_collider.picked);
        } else {
            assert_eq!(obj_static.auto_collider.picked, Some(ColliderKind::Trimesh));
            assert_eq!(obj.auto_collider.picked, Some(ColliderKind::ConvexHull));
        }
    }

    #[test]
    fn obj_fixture_mesh_info_and_game_object_pick() {
        let m = parse_obj_bytes(OBJ_FIXTURE.as_bytes(), "cube.obj").unwrap();
        let info = m
            .mesh_info
            .as_ref()
            .expect("OBJ fixture must have mesh_info");
        assert_eq!(info.vertex_count, 4);
        assert_eq!(info.triangle_count, 2);
        assert_eq!(info.extents, [1.0, 1.0, 0.0]);
        assert!(!info.is_terrain, "a lone quad is not a terrain");
        let obj = m.to_game_object("obj-cube");
        assert_eq!(obj.auto_collider.picked, Some(ColliderKind::Box));
        assert_eq!(obj.physics.shape, engine_core::Shape::Box);
        assert!(obj.auto_collider.enabled, "auto-collider defaults on");
    }

    #[test]
    fn obj_l_prism_end_to_end_is_concave() {
        // Same L-prism as the soup test, written out as OBJ text, so the
        // OBJ parser path (not just analyze_mesh) proves concavity.
        let (p, idx) = l_prism();
        let mut text = String::from("o LPrism\n");
        for v in &p {
            text.push_str(&format!("v {} {} {}\n", v[0], v[1], v[2]));
        }
        for t in idx.chunks(3) {
            text.push_str(&format!("f {} {} {}\n", t[0] + 1, t[1] + 1, t[2] + 1));
        }
        let m = parse_obj_bytes(text.as_bytes(), "lprism.obj").unwrap();
        let info = m
            .mesh_info
            .as_ref()
            .expect("L-prism OBJ must have mesh_info");
        assert!(!info.is_convex);
        assert_eq!(
            m.to_game_object_with_static("obj-l", true)
                .auto_collider
                .picked,
            Some(ColliderKind::Trimesh)
        );
        assert_eq!(
            m.to_game_object("obj-l").auto_collider.picked,
            Some(ColliderKind::ConvexHull)
        );
    }
}

#[cfg(test)]
mod large_coordinate_audit_regressions {
    use super::*;

    #[test]
    fn finite_coordinate_range_does_not_produce_infinite_extents() {
        let max = f32::MAX;
        let positions = [[-max, 0.0, 0.0], [max, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let info = analyze_mesh(&positions, &[0, 1, 2]);
        assert_eq!(info.extents[0], f32::MAX);
        assert!(info.extents.iter().all(|extent| extent.is_finite()));
    }

    #[test]
    fn large_finite_concave_mesh_is_not_misclassified_as_convex() {
        let footprint = [
            [0.0, 0.0],
            [2.0, 0.0],
            [2.0, 1.0],
            [1.0, 1.0],
            [1.0, 2.0],
            [0.0, 2.0],
        ];
        let mut positions = Vec::new();
        for [x, y] in footprint {
            positions.push([x * 1.0e10, y * 1.0e10, 0.0]);
        }
        for [x, y] in footprint {
            positions.push([x * 1.0e10, y * 1.0e10, 1.0e10]);
        }
        let mut indices = Vec::new();
        for k in 1..5 {
            indices.extend([0, (k + 1) as u32, k as u32]);
        }
        for k in 1..5 {
            indices.extend([6, (6 + k) as u32, (6 + k + 1) as u32]);
        }
        for edge in 0..6 {
            let a = edge as u32;
            let b = ((edge + 1) % 6) as u32;
            indices.extend([a, b, b + 6, a, b + 6, a + 6]);
        }

        let info = analyze_mesh(&positions, &indices);
        assert!(info.extents.iter().all(|extent| extent.is_finite()));
        assert!(!info.is_convex);
    }
}
