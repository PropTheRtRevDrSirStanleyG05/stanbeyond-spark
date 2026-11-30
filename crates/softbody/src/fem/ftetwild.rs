//! Optional process adapter for an explicitly supplied fTetWild executable.
//!
//! No fTetWild source or binary is linked or bundled. This module invokes the
//! executable the caller names, requests ASCII Medit output, then validates
//! the tetrahedra and sanity-checks sampled exterior points, total boundary
//! area, and enclosed volume against the input within the configured tolerance.

use super::{determinant, edge_matrix, NeoHookeanMaterial, TetrahedralBody};
use crate::SoftBodyError;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use thiserror::Error;

static NEXT_WORKSPACE_ID: AtomicU64 = AtomicU64::new(0);
const MAX_LOG_BYTES: u64 = 64 * 1024;

/// Configuration for an external fTetWild CLI invocation.
///
/// `executable` must point to a compatible fTetWild build. The library does
/// not install, fetch, or distribute it. Defaults request an edge length of
/// 5% of the input bounding-box diagonal, the upstream 0.001 envelope ratio,
/// one worker, and a five-minute timeout.
#[derive(Debug, Clone)]
pub struct FtetwildOptions {
    pub executable: PathBuf,
    pub ideal_edge_length_ratio: f64,
    pub envelope_tolerance_ratio: f64,
    pub max_threads: usize,
    pub timeout: Duration,
}

impl FtetwildOptions {
    pub fn new(executable: impl Into<PathBuf>) -> Self {
        Self {
            executable: executable.into(),
            ideal_edge_length_ratio: 0.05,
            envelope_tolerance_ratio: 1.0e-3,
            max_threads: 1,
            timeout: Duration::from_secs(300),
        }
    }

    fn validate(&self) -> Result<(), FtetwildError> {
        if self.executable.as_os_str().is_empty() {
            return Err(FtetwildError::InvalidInput(
                "fTetWild executable path must not be empty".into(),
            ));
        }
        if !self.ideal_edge_length_ratio.is_finite() || self.ideal_edge_length_ratio <= 0.0 {
            return Err(FtetwildError::InvalidInput(
                "ideal edge-length ratio must be finite and positive".into(),
            ));
        }
        if !self.envelope_tolerance_ratio.is_finite()
            || self.envelope_tolerance_ratio <= 0.0
            || self.envelope_tolerance_ratio > 0.1
        {
            return Err(FtetwildError::InvalidInput(
                "envelope tolerance ratio must be finite and in (0, 0.1]".into(),
            ));
        }
        if self.max_threads == 0 || self.max_threads > u32::MAX as usize {
            return Err(FtetwildError::InvalidInput(
                "max_threads must be in 1..=u32::MAX".into(),
            ));
        }
        if self.timeout.is_zero() {
            return Err(FtetwildError::InvalidInput(
                "fTetWild timeout must be greater than zero".into(),
            ));
        }
        Ok(())
    }
}

/// Failure to invoke fTetWild or validate its generated tetrahedral mesh.
#[derive(Debug, Error)]
pub enum FtetwildError {
    #[error("invalid fTetWild request: {0}")]
    InvalidInput(String),
    #[error("fTetWild I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("fTetWild timed out after {0:?}")]
    Timeout(Duration),
    #[error("fTetWild exited unsuccessfully ({status}): {message}")]
    ProcessFailed { status: String, message: String },
    #[error("invalid fTetWild Medit output: {0}")]
    InvalidOutput(String),
    #[error(transparent)]
    InvalidBody(#[from] SoftBodyError),
}

impl TetrahedralBody {
    /// Tetrahedralize a closed, consistently oriented triangle surface using
    /// an explicitly supplied fTetWild executable.
    ///
    /// The adapter makes a temporary OBJ, invokes fTetWild with `--no-binary`,
    /// and parses its ASCII Medit `.mesh` output. It does not claim that every
    /// arbitrary PLC is supported: the input must be a closed, consistently
    /// wound 2-manifold surface. Sampled output-boundary points, total surface
    /// area, and summed tetrahedral volume are checked against the input within
    /// conservative tolerance bounds; these are sanity checks, not a formal
    /// proof for arbitrary PLCs. The executable remains a separately obtained
    /// native dependency.
    pub fn from_ftetwild_surface(
        surface_positions: Vec<[f32; 3]>,
        surface_triangles: Vec<[usize; 3]>,
        material: NeoHookeanMaterial,
        options: &FtetwildOptions,
    ) -> Result<Self, FtetwildError> {
        options.validate()?;
        material.validate()?;
        let input = validate_surface(&surface_positions, &surface_triangles)?;
        let workspace = TempWorkspace::create()?;
        let input_path = workspace.path.join("surface.obj");
        let output_path = workspace.path.join("tetmesh.mesh");
        let stdout_path = workspace.path.join("stdout.log");
        let stderr_path = workspace.path.join("stderr.log");

        write_obj(&input_path, &surface_positions, &input.oriented_triangles)?;
        let stdout = File::create(&stdout_path)?;
        let stderr = File::create(&stderr_path)?;
        let mut child = Command::new(&options.executable)
            .arg("--input")
            .arg(&input_path)
            .arg("--output")
            .arg(&output_path)
            .arg("--no-binary")
            .arg("--is-quiet")
            .arg("--manifold-surface")
            .arg("--lr")
            .arg(options.ideal_edge_length_ratio.to_string())
            .arg("--epsr")
            .arg(options.envelope_tolerance_ratio.to_string())
            .arg("--max-threads")
            .arg(options.max_threads.to_string())
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr))
            .spawn()?;
        let start = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if start.elapsed() >= options.timeout {
                let _ = child.kill();
                let _ = child.wait();
                return Err(FtetwildError::Timeout(options.timeout));
            }
            thread::sleep(Duration::from_millis(20));
        };
        if !status.success() {
            return Err(FtetwildError::ProcessFailed {
                status: status.to_string(),
                message: read_log_tail(&stdout_path, &stderr_path),
            });
        }

        let (positions, tetrahedra) = parse_medit_mesh(BufReader::new(File::open(&output_path)?))?;
        let body = Self::new(positions, tetrahedra, material)?;
        // This checks that element faces form a consistently oriented exterior
        // rather than accepting a mesh with missing or multiply-used facets.
        let exterior = body.deformed_surface_mesh()?;
        validate_boundary_coverage(
            &surface_positions,
            &input.oriented_triangles,
            &body,
            &exterior,
            &input,
            options.envelope_tolerance_ratio,
        )?;
        Ok(body)
    }
}

struct TempWorkspace {
    path: PathBuf,
}

impl TempWorkspace {
    fn create() -> Result<Self, FtetwildError> {
        let base = std::env::temp_dir();
        for _ in 0..128 {
            let id = NEXT_WORKSPACE_ID.fetch_add(1, Ordering::Relaxed);
            let path = base.join(format!("stanbeyond-ftetwild-{}-{id}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err(FtetwildError::InvalidInput(
            "could not allocate a unique temporary workspace".into(),
        ))
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct SurfaceInfo {
    oriented_triangles: Vec<[usize; 3]>,
    diagonal: f64,
    area: f64,
    signed_volume: f64,
}

fn validate_surface(
    positions: &[[f32; 3]],
    triangles: &[[usize; 3]],
) -> Result<SurfaceInfo, FtetwildError> {
    if positions.len() < 4 || triangles.len() < 4 {
        return Err(FtetwildError::InvalidInput(
            "surface needs at least four vertices and four triangles".into(),
        ));
    }
    if positions.iter().flatten().any(|value| !value.is_finite()) {
        return Err(FtetwildError::InvalidInput(
            "surface positions must be finite".into(),
        ));
    }
    let mut bounds_min = [f64::INFINITY; 3];
    let mut bounds_max = [f64::NEG_INFINITY; 3];
    for position in positions {
        for axis in 0..3 {
            let value = f64::from(position[axis]);
            bounds_min[axis] = bounds_min[axis].min(value);
            bounds_max[axis] = bounds_max[axis].max(value);
        }
    }
    let diagonal = length(sub(bounds_max, bounds_min));
    if !diagonal.is_finite() || diagonal <= 0.0 {
        return Err(FtetwildError::InvalidInput(
            "surface must have finite three-dimensional extent".into(),
        ));
    }
    let area_epsilon = diagonal * diagonal * 1.0e-12;
    let mut edges: HashMap<(usize, usize), (usize, i32)> = HashMap::new();
    let mut faces = std::collections::HashSet::new();
    let mut used = vec![false; positions.len()];
    let mut area = 0.0;
    let mut oriented_triangles = triangles.to_vec();
    for triangle in &oriented_triangles {
        let [a, b, c] = *triangle;
        if a >= positions.len() || b >= positions.len() || c >= positions.len() {
            return Err(FtetwildError::InvalidInput(
                "surface triangle index is out of range".into(),
            ));
        }
        if a == b || b == c || c == a {
            return Err(FtetwildError::InvalidInput(
                "surface triangles must use three distinct vertices".into(),
            ));
        }
        let mut key = [a, b, c];
        key.sort_unstable();
        if !faces.insert(key) {
            return Err(FtetwildError::InvalidInput(
                "surface contains a duplicate triangle".into(),
            ));
        }
        used[a] = true;
        used[b] = true;
        used[c] = true;
        let pa = to_vec3(positions[a]);
        let pb = to_vec3(positions[b]);
        let pc = to_vec3(positions[c]);
        let normal = cross(sub(pb, pa), sub(pc, pa));
        let triangle_area = length(normal) * 0.5;
        if !triangle_area.is_finite() || triangle_area <= area_epsilon {
            return Err(FtetwildError::InvalidInput(
                "surface contains a degenerate triangle".into(),
            ));
        }
        area += triangle_area;
        for (from, to) in [(a, b), (b, c), (c, a)] {
            let key = (from.min(to), from.max(to));
            let direction = if from < to { 1 } else { -1 };
            let entry = edges.entry(key).or_default();
            entry.0 += 1;
            entry.1 += direction;
        }
    }
    if used.iter().any(|is_used| !is_used) {
        return Err(FtetwildError::InvalidInput(
            "surface contains unused vertices".into(),
        ));
    }
    if edges
        .values()
        .any(|(occurrences, winding)| *occurrences != 2 || *winding != 0)
    {
        return Err(FtetwildError::InvalidInput(
            "surface must be closed and consistently wound with exactly two incident faces per edge".into(),
        ));
    }
    let origin = scale(add(bounds_min, bounds_max), 0.5);
    let mut signed_volume = 0.0;
    for [a, b, c] in &oriented_triangles {
        let pa = sub(to_vec3(positions[*a]), origin);
        let pb = sub(to_vec3(positions[*b]), origin);
        let pc = sub(to_vec3(positions[*c]), origin);
        signed_volume += dot(pa, cross(pb, pc)) / 6.0;
    }
    if !signed_volume.is_finite() || signed_volume.abs() <= diagonal.powi(3) * 1.0e-12 {
        return Err(FtetwildError::InvalidInput(
            "surface encloses negligible or non-finite signed volume".into(),
        ));
    }
    if signed_volume < 0.0 {
        for triangle in &mut oriented_triangles {
            triangle.swap(1, 2);
        }
        signed_volume = -signed_volume;
    }
    Ok(SurfaceInfo {
        oriented_triangles,
        diagonal,
        area,
        signed_volume,
    })
}

fn write_obj(
    path: &Path,
    positions: &[[f32; 3]],
    triangles: &[[usize; 3]],
) -> Result<(), FtetwildError> {
    let mut file = File::create(path)?;
    for [x, y, z] in positions {
        writeln!(file, "v {x} {y} {z}")?;
    }
    for [a, b, c] in triangles {
        writeln!(file, "f {} {} {}", a + 1, b + 1, c + 1)?;
    }
    file.flush()?;
    Ok(())
}

fn read_log_tail(stdout: &Path, stderr: &Path) -> String {
    let read_tail = |path: &Path| -> String {
        let Ok(metadata) = fs::metadata(path) else {
            return String::new();
        };
        let Ok(mut file) = File::open(path) else {
            return String::new();
        };
        let start = metadata.len().saturating_sub(MAX_LOG_BYTES);
        if start > 0 {
            use std::io::{Seek, SeekFrom};
            if file.seek(SeekFrom::Start(start)).is_err() {
                return String::new();
            }
        }
        let mut text = String::new();
        if std::io::Read::read_to_string(&mut file, &mut text).is_err() {
            return String::new();
        }
        text
    };
    let out = read_tail(stdout);
    let err = read_tail(stderr);
    let combined = format!("stdout: {}\nstderr: {}", out.trim(), err.trim());
    if combined.len() > MAX_LOG_BYTES as usize + 64 {
        combined[combined.len() - (MAX_LOG_BYTES as usize)..].to_owned()
    } else {
        combined
    }
}

type ParsedMeditMesh = (Vec<[f32; 3]>, Vec<[usize; 4]>);

fn parse_medit_mesh<R: BufRead>(reader: R) -> Result<ParsedMeditMesh, FtetwildError> {
    let mut lines = reader.lines();
    let mut positions = None;
    let mut tetrahedra = None;
    let mut saw_end = false;
    while let Some(tokens) = next_data_line(&mut lines)? {
        let section = tokens[0].as_str();
        match section {
            "MeshVersionFormatted" => {}
            "Dimension" => {
                let value = tokens
                    .get(1)
                    .ok_or_else(|| invalid_output("missing mesh dimension"))?;
                if value.parse::<u32>().ok() != Some(3) {
                    return Err(invalid_output(
                        "only three-dimensional Medit meshes are supported",
                    ));
                }
            }
            "Vertices" => {
                if positions.is_some() {
                    return Err(invalid_output("duplicate Vertices section"));
                }
                let count = section_count(&tokens, &mut lines, "Vertices")?;
                let mut vertices = Vec::with_capacity(count);
                for _ in 0..count {
                    let row = required_data_line(&mut lines, "vertex record")?;
                    if row.len() < 4 {
                        return Err(invalid_output("vertex record needs x, y, z, and reference"));
                    }
                    let vertex = [
                        parse_f32(&row[0])?,
                        parse_f32(&row[1])?,
                        parse_f32(&row[2])?,
                    ];
                    if vertex.iter().any(|value| !value.is_finite()) {
                        return Err(invalid_output("vertex coordinates must be finite"));
                    }
                    vertices.push(vertex);
                }
                positions = Some(vertices);
            }
            "Triangles" => {
                let count = section_count(&tokens, &mut lines, "Triangles")?;
                for _ in 0..count {
                    let row = required_data_line(&mut lines, "triangle record")?;
                    if row.len() < 4 {
                        return Err(invalid_output(
                            "triangle record needs three indices and a reference",
                        ));
                    }
                }
            }
            "Tetrahedra" => {
                if tetrahedra.is_some() {
                    return Err(invalid_output("duplicate Tetrahedra section"));
                }
                let count = section_count(&tokens, &mut lines, "Tetrahedra")?;
                let mut cells = Vec::with_capacity(count);
                for _ in 0..count {
                    let row = required_data_line(&mut lines, "tetrahedron record")?;
                    if row.len() < 5 {
                        return Err(invalid_output(
                            "tetrahedron record needs four indices and a reference",
                        ));
                    }
                    let mut tet = [0usize; 4];
                    for slot in 0..4 {
                        let one_based = row[slot]
                            .parse::<usize>()
                            .map_err(|_| invalid_output("invalid tetrahedron index"))?;
                        if one_based == 0 {
                            return Err(invalid_output(
                                "Medit indices are one-based and must be positive",
                            ));
                        }
                        tet[slot] = one_based - 1;
                    }
                    cells.push(tet);
                }
                tetrahedra = Some(cells);
            }
            "End" => {
                saw_end = true;
                break;
            }
            other => {
                return Err(invalid_output(format!(
                    "unsupported Medit section or header '{other}'"
                )));
            }
        }
    }
    if !saw_end {
        return Err(invalid_output("missing End marker"));
    }
    let positions = positions.ok_or_else(|| invalid_output("missing Vertices section"))?;
    let tetrahedra = tetrahedra.ok_or_else(|| invalid_output("missing Tetrahedra section"))?;
    if positions.len() < 4 || tetrahedra.is_empty() {
        return Err(invalid_output(
            "mesh must contain at least four vertices and one tetrahedron",
        ));
    }
    for tet in &tetrahedra {
        if tet.iter().any(|&index| index >= positions.len()) {
            return Err(invalid_output("tetrahedron index is out of range"));
        }
    }
    let mut positive_tets = tetrahedra;
    for tet in &mut positive_tets {
        let signed = determinant(edge_matrix(&positions, tet));
        if !signed.is_finite() {
            return Err(invalid_output("tetrahedron has non-finite signed volume"));
        }
        if signed < 0.0 {
            tet.swap(1, 2);
        }
    }
    Ok((positions, positive_tets))
}

fn next_data_line<I>(lines: &mut I) -> Result<Option<Vec<String>>, FtetwildError>
where
    I: Iterator<Item = Result<String, std::io::Error>>,
{
    for line in lines {
        let line = line.map_err(FtetwildError::Io)?;
        let content = line.split('#').next().unwrap_or_default();
        let tokens: Vec<String> = content.split_whitespace().map(str::to_owned).collect();
        if !tokens.is_empty() {
            return Ok(Some(tokens));
        }
    }
    Ok(None)
}

fn required_data_line<I>(lines: &mut I, what: &str) -> Result<Vec<String>, FtetwildError>
where
    I: Iterator<Item = Result<String, std::io::Error>>,
{
    next_data_line(lines)?
        .ok_or_else(|| invalid_output(format!("unexpected end of file while reading {what}")))
}

fn section_count<I>(header: &[String], lines: &mut I, section: &str) -> Result<usize, FtetwildError>
where
    I: Iterator<Item = Result<String, std::io::Error>>,
{
    if header.len() > 2 {
        return Err(invalid_output(format!(
            "unexpected tokens after {section} header"
        )));
    }
    if header.len() == 2 {
        header[1]
            .parse::<usize>()
            .map_err(|_| invalid_output(format!("invalid {section} count")))
    } else {
        let row = required_data_line(lines, &format!("{section} count"))?;
        if row.len() != 1 {
            return Err(invalid_output(format!(
                "{section} count must be a single integer"
            )));
        }
        row[0]
            .parse::<usize>()
            .map_err(|_| invalid_output(format!("invalid {section} count")))
    }
}

fn parse_f32(token: &str) -> Result<f32, FtetwildError> {
    token
        .parse::<f32>()
        .map_err(|_| invalid_output("invalid floating-point vertex coordinate"))
}

fn validate_boundary_coverage(
    source_positions: &[[f32; 3]],
    source_triangles: &[[usize; 3]],
    body: &TetrahedralBody,
    exterior: &super::DeformedSurfaceMesh,
    source: &SurfaceInfo,
    envelope_ratio: f64,
) -> Result<(), FtetwildError> {
    let tolerance = (source.diagonal * envelope_ratio * 2.0).max(source.diagonal * 1.0e-7);
    let mut source_order: Vec<usize> = (0..source_triangles.len()).collect();
    let source_bounds: Vec<([f64; 3], [f64; 3])> = source_triangles
        .iter()
        .map(|triangle| triangle_bounds(source_positions, *triangle))
        .collect();
    source_order.sort_by(|&a, &b| source_bounds[a].0[0].total_cmp(&source_bounds[b].0[0]));
    let mut output_surface_area = 0.0;
    for face in exterior.indices.chunks_exact(3) {
        let out_tri = [face[0] as usize, face[1] as usize, face[2] as usize];
        let points = out_tri.map(|index| to_vec3(exterior.positions[index]));
        let normal = cross(sub(points[1], points[0]), sub(points[2], points[0]));
        let area = length(normal) * 0.5;
        if !area.is_finite() || area <= source.diagonal * source.diagonal * 1.0e-14 {
            return Err(invalid_output(
                "generated boundary contains a degenerate triangle",
            ));
        }
        output_surface_area += area;
        for sample in triangle_samples(points) {
            if !point_on_surface(
                sample,
                source_positions,
                source_triangles,
                &source_order,
                &source_bounds,
                tolerance,
            ) {
                return Err(invalid_output(
                    "generated exterior does not lie on the supplied input surface within the envelope tolerance",
                ));
            }
        }
    }
    let surface_area_tolerance = source.area * 1.0e-5 + source.area * envelope_ratio * 8.0;
    if (output_surface_area - source.area).abs() > surface_area_tolerance {
        return Err(invalid_output(
            "generated boundary area differs excessively from input surface",
        ));
    }

    let mut output_volume = 0.0;
    for tet in &body.tetrahedra {
        output_volume += determinant(edge_matrix(&body.rest_positions, tet)) / 6.0;
    }
    let volume_tolerance = (source.area * source.diagonal * envelope_ratio * 8.0)
        .max(source.diagonal.powi(3) * 1.0e-6);
    if !output_volume.is_finite() || (output_volume - source.signed_volume).abs() > volume_tolerance
    {
        return Err(invalid_output(format!(
            "generated tetrahedral volume {output_volume} does not match input volume {} within {volume_tolerance}",
            source.signed_volume
        )));
    }
    Ok(())
}

fn triangle_samples(points: [[f64; 3]; 3]) -> Vec<[f64; 3]> {
    let [a, b, c] = points;
    let weights = [
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
        [0.5, 0.5, 0.0],
        [0.0, 0.5, 0.5],
        [0.5, 0.0, 0.5],
        [1.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0],
        [0.5, 0.25, 0.25],
        [0.25, 0.5, 0.25],
        [0.25, 0.25, 0.5],
        [0.75, 0.125, 0.125],
        [0.125, 0.75, 0.125],
        [0.125, 0.125, 0.75],
    ];
    weights
        .into_iter()
        .map(|[wa, wb, wc]| add(add(scale(a, wa), scale(b, wb)), scale(c, wc)))
        .collect()
}

fn point_on_surface(
    point: [f64; 3],
    positions: &[[f32; 3]],
    triangles: &[[usize; 3]],
    order: &[usize],
    bounds: &[([f64; 3], [f64; 3])],
    tolerance: f64,
) -> bool {
    let stop = order.partition_point(|&index| bounds[index].0[0] <= point[0] + tolerance);
    for &candidate in &order[..stop] {
        let (min, max) = bounds[candidate];
        if (0..3)
            .any(|axis| point[axis] < min[axis] - tolerance || point[axis] > max[axis] + tolerance)
        {
            continue;
        }
        let [a, b, c] = triangles[candidate];
        let facet = [a, b, c].map(|index| to_vec3(positions[index]));
        if point_in_triangle(point, facet, tolerance) {
            return true;
        }
    }
    false
}

fn point_in_triangle(point: [f64; 3], triangle: [[f64; 3]; 3], tolerance: f64) -> bool {
    let [a, b, c] = triangle;
    let ab = sub(b, a);
    let ac = sub(c, a);
    let normal = cross(ab, ac);
    let normal_length = length(normal);
    if normal_length == 0.0 || dot(sub(point, a), normal).abs() / normal_length > tolerance {
        return false;
    }
    let d00 = dot(ab, ab);
    let d01 = dot(ab, ac);
    let d11 = dot(ac, ac);
    let ap = sub(point, a);
    let d20 = dot(ap, ab);
    let d21 = dot(ap, ac);
    let denominator = d00 * d11 - d01 * d01;
    if denominator <= 0.0 {
        return false;
    }
    let v = (d11 * d20 - d01 * d21) / denominator;
    let w = (d00 * d21 - d01 * d20) / denominator;
    let u = 1.0 - v - w;
    let barycentric_tolerance =
        (tolerance / length(ab).max(length(ac)).max(length(sub(c, b)))).min(0.1);
    u >= -barycentric_tolerance
        && v >= -barycentric_tolerance
        && w >= -barycentric_tolerance
        && u <= 1.0 + barycentric_tolerance
        && v <= 1.0 + barycentric_tolerance
        && w <= 1.0 + barycentric_tolerance
}

fn triangle_bounds(positions: &[[f32; 3]], triangle: [usize; 3]) -> ([f64; 3], [f64; 3]) {
    triangle_bounds_from_points(triangle.map(|index| to_vec3(positions[index])))
}

fn triangle_bounds_from_points(points: [[f64; 3]; 3]) -> ([f64; 3], [f64; 3]) {
    let mut min = [f64::INFINITY; 3];
    let mut max = [f64::NEG_INFINITY; 3];
    for point in points {
        for axis in 0..3 {
            min[axis] = min[axis].min(point[axis]);
            max[axis] = max[axis].max(point[axis]);
        }
    }
    (min, max)
}

fn to_vec3(value: [f32; 3]) -> [f64; 3] {
    [
        f64::from(value[0]),
        f64::from(value[1]),
        f64::from(value[2]),
    ]
}

fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn scale(a: [f64; 3], factor: f64) -> [f64; 3] {
    [a[0] * factor, a[1] * factor, a[2] * factor]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn length(a: [f64; 3]) -> f64 {
    dot(a, a).sqrt()
}

fn invalid_output(message: impl Into<String>) -> FtetwildError {
    FtetwildError::InvalidOutput(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn parses_ascii_medit_and_normalizes_tetrahedron_orientation() {
        let mesh = "MeshVersionFormatted 1\nDimension 3\nVertices\n4\n0 0 0 0\n1 0 0 0\n0 1 0 0\n0 0 1 0\nTriangles\n0\nTetrahedra\n1\n1 3 2 4 0\nEnd\n";
        let (positions, tetrahedra) = parse_medit_mesh(Cursor::new(mesh)).unwrap();
        assert_eq!(positions.len(), 4);
        assert!(determinant(edge_matrix(&positions, &tetrahedra[0])) > 0.0);
    }

    #[test]
    fn rejects_zero_based_and_out_of_range_tetrahedron_indices() {
        let zero_based = "MeshVersionFormatted 1\nDimension 3\nVertices 4\n0 0 0 0\n1 0 0 0\n0 1 0 0\n0 0 1 0\nTetrahedra 1\n0 2 3 4 0\nEnd\n";
        assert!(parse_medit_mesh(Cursor::new(zero_based)).is_err());
        let out_of_range = "MeshVersionFormatted 1\nDimension 3\nVertices 4\n0 0 0 0\n1 0 0 0\n0 1 0 0\n0 0 1 0\nTetrahedra 1\n1 2 3 5 0\nEnd\n";
        assert!(parse_medit_mesh(Cursor::new(out_of_range)).is_err());
    }

    #[test]
    fn external_ftetwild_c_prism_smoke_when_binary_is_configured() {
        let Ok(executable) = std::env::var("STANBEYOND_FTETWILD_BIN") else {
            return;
        };
        let (positions, triangles) = c_prism_surface();
        let material = NeoHookeanMaterial::new(1_000.0, 0.3, 1_000.0).unwrap();
        let mut options = FtetwildOptions::new(executable);
        options.max_threads = 2;
        let body = TetrahedralBody::from_ftetwild_surface(positions, triangles, material, &options)
            .unwrap_or_else(|error| panic!("fTetWild C-prism integration failed: {error}"));
        let volume: f64 = body
            .tetrahedra
            .iter()
            .map(|tet| determinant(edge_matrix(&body.rest_positions, tet)) / 6.0)
            .sum();
        assert!((volume - 7.0).abs() < 2.0e-4, "volume was {volume}");
    }

    fn c_prism_surface() -> (Vec<[f32; 3]>, Vec<[usize; 3]>) {
        let xy = [
            (0, 0),
            (1, 0),
            (3, 0),
            (3, 1),
            (1, 1),
            (0, 1),
            (0, 2),
            (1, 2),
            (3, 2),
            (3, 3),
            (1, 3),
            (0, 3),
        ];
        let mut positions = Vec::new();
        let mut ids = HashMap::new();
        for z in 0..=1 {
            for &(x, y) in &xy {
                let index = positions.len();
                positions.push([x as f32, y as f32, z as f32]);
                ids.insert((x, y, z), index);
            }
        }
        let cell_bounds = [
            ((0, 0, 0), (1, 1, 1)),
            ((0, 1, 0), (1, 2, 1)),
            ((0, 2, 0), (1, 3, 1)),
            ((1, 0, 0), (3, 1, 1)),
            ((1, 2, 0), (3, 3, 1)),
        ];
        let mut counts = HashMap::<[usize; 3], ([usize; 3], usize)>::new();
        for (min, max) in cell_bounds {
            for triangle in box_triangles(&ids, min, max) {
                let mut key = triangle;
                key.sort_unstable();
                let entry = counts.entry(key).or_insert((triangle, 0));
                entry.1 += 1;
            }
        }
        let triangles = counts
            .into_values()
            .filter_map(|(triangle, count)| (count == 1).then_some(triangle))
            .collect();
        (positions, triangles)
    }

    fn box_triangles(
        ids: &HashMap<(i32, i32, i32), usize>,
        min: (i32, i32, i32),
        max: (i32, i32, i32),
    ) -> Vec<[usize; 3]> {
        let (x0, y0, z0) = min;
        let (x1, y1, z1) = max;
        let quads = [
            [(x0, y0, z0), (x0, y0, z1), (x0, y1, z1), (x0, y1, z0)],
            [(x1, y0, z0), (x1, y1, z0), (x1, y1, z1), (x1, y0, z1)],
            [(x0, y0, z0), (x1, y0, z0), (x1, y0, z1), (x0, y0, z1)],
            [(x0, y1, z0), (x0, y1, z1), (x1, y1, z1), (x1, y1, z0)],
            [(x0, y0, z0), (x0, y1, z0), (x1, y1, z0), (x1, y0, z0)],
            [(x0, y0, z1), (x1, y0, z1), (x1, y1, z1), (x0, y1, z1)],
        ];
        let center = [
            f64::from(x0 + x1) * 0.5,
            f64::from(y0 + y1) * 0.5,
            f64::from(z0 + z1) * 0.5,
        ];
        let mut result = Vec::new();
        for quad in quads {
            let vertices = quad.map(|point| ids[&point]);
            let mut diagonal_a = [vertices[0], vertices[2]];
            let mut diagonal_b = [vertices[1], vertices[3]];
            diagonal_a.sort_unstable();
            diagonal_b.sort_unstable();
            let mut pair = if diagonal_a <= diagonal_b {
                [
                    [vertices[0], vertices[1], vertices[2]],
                    [vertices[0], vertices[2], vertices[3]],
                ]
            } else {
                [
                    [vertices[0], vertices[1], vertices[3]],
                    [vertices[1], vertices[2], vertices[3]],
                ]
            };
            let points =
                quad.map(|point| [f64::from(point.0), f64::from(point.1), f64::from(point.2)]);
            let face_center = points
                .iter()
                .copied()
                .fold([0.0; 3], add)
                .map(|value| value * 0.25);
            for triangle in &mut pair {
                let lookup =
                    |index: usize| points[vertices.iter().position(|&v| v == index).unwrap()];
                let normal = cross(
                    sub(lookup(triangle[1]), lookup(triangle[0])),
                    sub(lookup(triangle[2]), lookup(triangle[0])),
                );
                if dot(normal, sub(center, face_center)) > 0.0 {
                    triangle.swap(1, 2);
                }
            }
            result.extend(pair);
        }
        result
    }
}
