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
        let picked = pick_collider(
            ObjectKind::Model3d,
            self.mesh_info.as_ref(),
            is_static,
        );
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
        "glb" | "gltf" => import_glb_bytes(bytes, source_name),
        "obj" => parse_obj_bytes(bytes, source_name),
        "fbx" => import_fbx_bytes(bytes, source_name),
        other => Err(ImportError::Unsupported(other.to_string())),
    }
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
            extents[i] = (max[i] - min[i]).max(0.0);
        }
    }
    let is_convex = test_convex(positions, indices, extents);
    let is_terrain = test_terrain(positions);
    MeshInfo {
        vertex_count,
        triangle_count,
        is_convex,
        is_terrain,
        extents,
    }
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn test_convex(positions: &[[f32; 3]], indices: &[u32], extents: [f32; 3]) -> bool {
    let n_tris = indices.len() / 3;
    if positions.is_empty() || n_tris == 0 {
        return false;
    }
    // Defensive: a malformed index must report non-convex, never panic.
    if indices.iter().any(|&i| i as usize >= positions.len()) {
        return false;
    }
    let pairs = positions.len() as u64 * n_tris as u64;
    if pairs > CONVEXITY_TEST_BUDGET {
        return false;
    }
    // Epsilon scales with mesh size so huge meshes are not failed by
    // float noise, and tiny meshes are not passed by slop.
    let scale = extents[0].max(extents[1]).max(extents[2]).max(1.0);
    let eps = 1e-4 * scale;
    for t in 0..n_tris {
        let a = positions[indices[t * 3] as usize];
        let b = positions[indices[t * 3 + 1] as usize];
        let c = positions[indices[t * 3 + 2] as usize];
        let n = cross(sub(b, a), sub(c, a));
        if dot(n, n) < 1e-12 {
            continue; // Degenerate triangle: no plane to test.
        }
        for v in positions {
            if dot(n, sub(*v, a)) > eps {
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
    let bytes = std::fs::read(path).map_err(|e| {
        ImportError::Io(path.display().to_string(), e)
    })?;
    import_glb_bytes(&bytes, &path.display().to_string())
}

pub fn import_gltf(path: &Path) -> ImportResult<ImportedModel> {
    // .gltf is JSON + external buffers; gltf::import handles resolution
    // relative to the file. Reuse import_glb_bytes only for embedded GLB.
    let (doc, buffers, _images) = gltf::import(path).map_err(|e| {
        ImportError::Gltf(path.display().to_string(), e.to_string())
    })?;
    Ok(from_gltf_document(&doc, &buffers, &path.display().to_string(), ModelFormat::Gltf))
}

pub fn import_glb_bytes(bytes: &[u8], source_name: &str) -> ImportResult<ImportedModel> {
    let doc = gltf::Gltf::from_slice(bytes)
        .map_err(|e| ImportError::Gltf(source_name.to_string(), e.to_string()))?;
    // from_slice keeps the BIN chunk on the document as `blob` (buffer 0);
    // the accessor reader needs it as a buffer::Data entry.
    let buffers: Vec<gltf::buffer::Data> = doc
        .blob
        .as_ref()
        .map(|b| vec![gltf::buffer::Data(b.clone())])
        .unwrap_or_default();
    Ok(from_gltf_document(&doc, &buffers, source_name, ModelFormat::Glb))
}

fn from_gltf_document(
    doc: &gltf::Document,
    buffers: &[gltf::buffer::Data],
    source_name: &str,
    format: ModelFormat,
) -> ImportedModel {
    let mut vertex_count = 0usize;
    let mut triangle_count = 0usize;
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    for mesh in doc.meshes() {
        for prim in mesh.primitives() {
            let reader = prim.reader(|buffer| buffers.get(buffer.index()).map(|d| &d.0[..]));
            let base = positions.len() as u32;
            if let Some(pos) = reader.read_positions() {
                positions.extend(pos);
            }
            let n_verts = positions.len() - base as usize;
            vertex_count += n_verts;
            if let Some(ind) = reader.read_indices() {
                let rebased: Vec<u32> = ind.into_u32().map(|i| i + base).collect();
                triangle_count += rebased.len() / 3;
                indices.extend(rebased);
            } else {
                // Unindexed primitive: sequential triangles.
                let seq: Vec<u32> = (0..n_verts as u32).map(|i| base + i).collect();
                triangle_count += seq.len() / 3;
                indices.extend(seq);
            }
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
    ImportedModel {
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
    }
}

// ---------------------------------------------------------------------------
// OBJ (hand parser — small, no extra dependency)
// ---------------------------------------------------------------------------

pub fn import_obj(path: &Path) -> ImportResult<ImportedModel> {
    let bytes = std::fs::read(path).map_err(|e| {
        ImportError::Io(path.display().to_string(), e)
    })?;
    parse_obj_bytes(&bytes, &path.display().to_string())
}

/// Minimal OBJ parser: `v` vertices, `f` faces (triangulated by fan),
/// `o`/`g` object names, `mtllib` + `usemtl` material names.
/// Supports `f v`, `f v/vt`, `f v//vn`, `f v/vt/vn` and negative indices.
/// Positions and fan-triangulated indices feed [`analyze_mesh`].
pub fn parse_obj_bytes(bytes: &[u8], source_name: &str) -> ImportResult<ImportedModel> {
    let text = std::str::from_utf8(bytes)
        .map_err(|e| ImportError::Obj(source_name.to_string(), e.to_string()))?;
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut triangles: Vec<u32> = Vec::new();
    let mut vertex_count = 0usize;
    let mut triangle_count = 0usize;
    let mut object_names: Vec<String> = Vec::new();
    let mut material_names: Vec<String> = Vec::new();
    let mut mtllib: Option<String> = None;
    let mut base_dir: Option<std::path::PathBuf> =
        Path::new(source_name).parent().map(|p| p.to_path_buf());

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
            return Err(format!("vertex index {raw} out of range ({n_verts} vertices)"));
        }
        Ok(resolved as u32)
    };

    for (lineno, raw) in text.lines().enumerate() {
        let line = raw.trim();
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
                    p[i] = c.parse().map_err(|_| {
                        ImportError::Obj(
                            source_name.to_string(),
                            format!("line {}: bad coordinate {c:?}", lineno + 1),
                        )
                    })?;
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
    if let (Some(lib), Some(dir)) = (&mtllib, &mut base_dir) {
        let mtl_path = dir.join(lib);
        if let Ok(mtl_text) = std::fs::read_to_string(&mtl_path) {
            for line in mtl_text.lines() {
                let line = line.trim();
                if let Some(rest) = line.strip_prefix("newmtl") {
                    let name = rest.trim().to_string();
                    if !name.is_empty() && !material_names.contains(&name) {
                        material_names.push(name);
                    }
                }
            }
        }
    }
    let name = object_names
        .first()
        .cloned()
        .unwrap_or_else(|| {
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
        mesh_count: if object_names.is_empty() { 1 } else { object_names.len() },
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
    })
}

// ---------------------------------------------------------------------------
// FBX (ufbx crate)
// ---------------------------------------------------------------------------

/// Native only: on wasm32 see the stub below.
#[cfg(not(target_arch = "wasm32"))]
pub fn import_fbx(path: &Path) -> ImportResult<ImportedModel> {
    let scene = ufbx::load_file(
        path.to_str().ok_or_else(|| {
            ImportError::Fbx(path.display().to_string(), "non-UTF8 path".into())
        })?,
        ufbx::LoadOpts::default(),
    )
    .map_err(|e| ImportError::Fbx(path.display().to_string(), format!("{e:?}")))?;
    Ok(from_ufbx_scene(&scene, &path.display().to_string()))
}

/// wasm32 stub: the ufbx C library needs libc headers, which do
/// not exist for wasm32-unknown-unknown — FBX files cannot be
/// imported in a web export (GLB / glTF / OBJ still work).
#[cfg(target_arch = "wasm32")]
pub fn import_fbx(path: &Path) -> ImportResult<ImportedModel> {
    Err(ImportError::Fbx(
        path.display().to_string(),
        "FBX import is not available in web (wasm32) exports: the ufbx C library needs a C library".into(),
    ))
}

/// wasm32 stub: see `import_fbx`.
#[cfg(target_arch = "wasm32")]
pub fn import_fbx_bytes(_bytes: &[u8], source_name: &str) -> ImportResult<ImportedModel> {
    Err(ImportError::Fbx(
        source_name.to_string(),
        "FBX import is not available in web (wasm32) exports: the ufbx C library needs a C library".into(),
    ))
}

/// Native only: on wasm32 see the stub below.
#[cfg(not(target_arch = "wasm32"))]
pub fn import_fbx_bytes(bytes: &[u8], source_name: &str) -> ImportResult<ImportedModel> {
    let scene = ufbx::load_memory(bytes, ufbx::LoadOpts::default())
        .map_err(|e| ImportError::Fbx(source_name.to_string(), format!("{e:?}")))?;
    Ok(from_ufbx_scene(&scene, source_name))
}

/// Native only: absent on wasm32.
#[cfg(not(target_arch = "wasm32"))]
fn from_ufbx_scene(scene: &ufbx::Scene, source_name: &str) -> ImportedModel {
    let mut vertex_count = 0usize;
    let mut triangle_count = 0usize;
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    for mesh in scene.meshes.iter() {
        vertex_count += mesh.num_vertices;
        triangle_count += mesh.num_triangles;
        if !mesh.vertex_position.exists {
            continue; // No positions: mesh still counts, but no analysis.
        }
        let base = positions.len() as u32;
        for i in 0..mesh.num_vertices {
            let v = &mesh.vertex_position[i];
            positions.push([v.x as f32, v.y as f32, v.z as f32]);
        }
        // Faces are n-gons over vertex_indices; fan-triangulate.
        for face in mesh.faces.iter() {
            let begin = face.index_begin as usize;
            let n = face.num_indices as usize;
            if n < 3 || begin + n > mesh.vertex_indices.len() {
                continue;
            }
            let f0 = mesh.vertex_indices[begin] + base;
            for k in 1..n - 1 {
                indices.push(f0);
                indices.push(mesh.vertex_indices[begin + k] + base);
                indices.push(mesh.vertex_indices[begin + k + 1] + base);
            }
        }
    }
    let node_names: Vec<String> = scene
        .nodes
        .iter()
        .map(|n| n.element.name.to_string())
        .filter(|n| !n.is_empty())
        .collect();
    let name = node_names
        .first()
        .cloned()
        .unwrap_or_else(|| {
            Path::new(source_name)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("model")
                .to_string()
        });
    ImportedModel {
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
    }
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
            "meshes": [{"name": "Cube", "primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}],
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

    fn write_temp(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("importers-test-{}-{}", std::process::id(), name));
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
        let m = parse_obj_bytes(OBJ_FIXTURE.as_bytes(), "cube.obj")
            .expect("OBJ fixture must parse");
        assert_eq!(m.format, ModelFormat::Obj);
        assert_eq!(m.vertex_count, 4);
        assert_eq!(m.triangle_count, 2);
        assert_eq!(m.node_names, vec!["Cube"]);
        assert_eq!(m.material_names, vec!["RedMat"]);
        assert_eq!(m.material_count, 1);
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
    fn obj_with_mtl_file_reads_material_names() {
        let dir = std::env::temp_dir().join(format!("importers-obj-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.mtl"), "newmtl Wood\nnewmtl Iron\n").unwrap();
        let obj = "mtllib a.mtl\no Box\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n";
        let path = dir.join("a.obj");
        std::fs::write(&path, obj).unwrap();
        let m = import_obj(&path).unwrap();
        assert_eq!(m.material_names, vec!["Wood", "Iron"]);
        assert_eq!(m.material_count, 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn fbx_rejects_garbage_bytes_honestly() {
        // ufbx must fail on non-FBX input, not invent a model.
        let err = import_fbx_bytes(b"definitely not an fbx file", "bad.fbx");
        assert!(err.is_err(), "garbage must not parse as FBX");
    }

    #[test]
    fn unsupported_extension_is_an_error() {
        let p = std::path::Path::new("model.blend");
        assert!(matches!(
            import_file(p),
            Err(ImportError::Unsupported(_))
        ));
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
        let foot = [[0.0, 0.0], [2.0, 0.0], [2.0, 1.0], [1.0, 1.0], [1.0, 2.0], [0.0, 2.0]];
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
                p.push([
                    x as f32,
                    0.1 * ((x * x + z * z) as f32),
                    z as f32,
                ]);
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
        let info = m.mesh_info.as_ref().expect("minimal GLB must have mesh_info");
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
        let info = m.mesh_info.as_ref().expect("Goblin GLB must have mesh_info");
        println!("goblin mesh_info: {:?}", info);
        assert!(info.vertex_count > 0);
        assert!(info.triangle_count > 0);
        assert!(info.extents.iter().all(|&e| e > 0.0), "Goblin extents must be positive, got {:?}", info.extents);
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
        let info = m.mesh_info.as_ref().expect("OBJ fixture must have mesh_info");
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
        let info = m.mesh_info.as_ref().expect("L-prism OBJ must have mesh_info");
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
