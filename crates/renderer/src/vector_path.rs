//! Filled 2D vector paths for screen-space renderer overlays.
//!
//! Paths use top-left-origin pixel coordinates, matching [`super::UiRect`].
//! Lyon supplies CPU tessellation only; the renderer uploads the generated
//! triangles through its existing wgpu overlay pass. This module supports filled
//! and stroked paths, but does not parse SVG documents or provide antialiasing.

use anyhow::{bail, Context, Result};
use lyon_path::math::point;
use lyon_path::Path;
pub use lyon_path::{LineCap, LineJoin};
use lyon_tessellation::{
    BuffersBuilder, FillOptions, FillRule, FillTessellator, FillVertex, StrokeOptions,
    StrokeTessellator, StrokeVertex, VertexBuffers,
};

use super::Vertex;

/// Maximum path commands accepted for a single UI shape.
const MAX_UI_PATH_COMMANDS: usize = 1_024;
/// Maximum output vertices accepted for a single tessellated path.
pub(crate) const MAX_UI_PATH_VERTICES: usize = 262_144;
/// Maximum vector shapes accepted in one overlay submission.
pub(crate) const MAX_UI_PATHS_PER_FRAME: usize = 128;
/// Cumulative geometry caps for one overlay submission.
pub(crate) const MAX_UI_PATH_VERTICES_PER_FRAME: usize = 1_000_000;
pub(crate) const MAX_UI_PATH_INDICES_PER_FRAME: usize = 3_000_000;
/// Coordinates are screen-space pixels; this limit protects tessellation from
/// extremely large off-screen geometry while still allowing oversized UI paths.
const MAX_UI_COORDINATE_ABS: f32 = 65_536.0;
const MIN_TOLERANCE: f32 = 0.1;
const MAX_TOLERANCE: f32 = 16.0;

/// Fill rule used to determine which parts of a multi-contour path are filled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiFillRule {
    /// Fill contours according to their winding direction.
    NonZero,
    /// Alternate between filled and unfilled regions as contours cross.
    EvenOdd,
}

#[derive(Debug, Clone, Copy)]
enum Command {
    MoveTo([f32; 2]),
    LineTo([f32; 2]),
    QuadraticTo([f32; 2], [f32; 2]),
    CubicTo([f32; 2], [f32; 2], [f32; 2]),
    Close,
}

/// One filled vector shape for a renderer UI overlay.
///
/// Build paths with [`UiPath::builder`]. All contours must be closed. Fill color
/// is linear RGBA, as for [`super::UiRect`].
#[derive(Debug, Clone)]
pub struct UiPath {
    commands: Vec<Command>,
    colour: [f32; 4],
    fill_rule: UiFillRule,
    tolerance: f32,
}

impl UiPath {
    /// Start a new filled path with a linear RGBA color.
    pub fn builder(colour: [f32; 4]) -> UiPathBuilder {
        UiPathBuilder {
            commands: Vec::new(),
            colour,
            fill_rule: UiFillRule::EvenOdd,
            tolerance: 0.25,
        }
    }

    /// Linear RGBA fill color.
    pub fn colour(&self) -> [f32; 4] {
        self.colour
    }
}

/// Fluent builder for a [`UiPath`]. Coordinates are top-left-origin pixels.
#[derive(Debug, Clone)]
pub struct UiPathBuilder {
    commands: Vec<Command>,
    colour: [f32; 4],
    fill_rule: UiFillRule,
    tolerance: f32,
}

impl UiPathBuilder {
    /// Begin a contour at `(x, y)`. Close any preceding contour before starting
    /// another one.
    pub fn move_to(mut self, x: f32, y: f32) -> Self {
        self.commands.push(Command::MoveTo([x, y]));
        self
    }

    /// Add a straight segment to `(x, y)`.
    pub fn line_to(mut self, x: f32, y: f32) -> Self {
        self.commands.push(Command::LineTo([x, y]));
        self
    }

    /// Add a quadratic Bézier segment using one control point and an endpoint.
    pub fn quadratic_to(mut self, control: [f32; 2], to: [f32; 2]) -> Self {
        self.commands.push(Command::QuadraticTo(control, to));
        self
    }

    /// Add a cubic Bézier segment using two control points and an endpoint.
    pub fn cubic_to(mut self, control1: [f32; 2], control2: [f32; 2], to: [f32; 2]) -> Self {
        self.commands.push(Command::CubicTo(control1, control2, to));
        self
    }

    /// Close the current contour back to its start point.
    pub fn close(mut self) -> Self {
        self.commands.push(Command::Close);
        self
    }

    /// Choose the fill rule. Defaults to [`UiFillRule::EvenOdd`].
    pub fn fill_rule(mut self, fill_rule: UiFillRule) -> Self {
        self.fill_rule = fill_rule;
        self
    }

    /// Set the maximum curve-flattening deviation in pixels. Values must be
    /// finite and between 0.1 and 16.0 pixels; the default is 0.25 pixels.
    pub fn tolerance(mut self, tolerance: f32) -> Self {
        self.tolerance = tolerance;
        self
    }

    /// Validate and finish this path.
    pub fn build(self) -> Result<UiPath> {
        if self.commands.is_empty() {
            bail!("UI path must contain at least one contour");
        }
        if self.commands.len() > MAX_UI_PATH_COMMANDS {
            bail!(
                "UI path has {} commands; maximum is {MAX_UI_PATH_COMMANDS}",
                self.commands.len()
            );
        }
        if self.colour.iter().any(|component| !component.is_finite()) {
            bail!("UI path colour must contain only finite values");
        }
        if !self.tolerance.is_finite() || !(MIN_TOLERANCE..=MAX_TOLERANCE).contains(&self.tolerance)
        {
            bail!(
                "UI path tolerance must be finite and between {MIN_TOLERANCE} and {MAX_TOLERANCE} pixels"
            );
        }

        let mut contour_open = false;
        let mut contour_count = 0usize;
        for command in &self.commands {
            match command {
                Command::MoveTo(point) => {
                    if contour_open {
                        bail!("UI path contours must be closed before starting another");
                    }
                    validate_point(*point)?;
                    contour_open = true;
                    contour_count += 1;
                }
                Command::LineTo(point) => {
                    require_open_contour(contour_open)?;
                    validate_point(*point)?;
                }
                Command::QuadraticTo(control, to) => {
                    require_open_contour(contour_open)?;
                    validate_point(*control)?;
                    validate_point(*to)?;
                }
                Command::CubicTo(control1, control2, to) => {
                    require_open_contour(contour_open)?;
                    validate_point(*control1)?;
                    validate_point(*control2)?;
                    validate_point(*to)?;
                }
                Command::Close => {
                    require_open_contour(contour_open)?;
                    contour_open = false;
                }
            }
        }
        if contour_open {
            bail!("UI path contours must be closed before build");
        }
        if contour_count == 0 {
            bail!("UI path must contain at least one contour");
        }

        Ok(UiPath {
            commands: self.commands,
            colour: self.colour,
            fill_rule: self.fill_rule,
            tolerance: self.tolerance,
        })
    }
}

fn require_open_contour(open: bool) -> Result<()> {
    if !open {
        bail!("UI path segment or close command requires an open contour");
    }
    Ok(())
}

fn validate_point(point: [f32; 2]) -> Result<()> {
    if point
        .iter()
        .any(|coordinate| !coordinate.is_finite() || coordinate.abs() > MAX_UI_COORDINATE_ABS)
    {
        bail!("UI path coordinates must be finite and within ±{MAX_UI_COORDINATE_ABS} pixels");
    }
    Ok(())
}

/// Convert one validated path into the renderer's triangle-list vertex format.
pub(crate) fn tessellate(path: &UiPath) -> Result<VertexBuffers<Vertex, u32>> {
    let mut builder = Path::builder();
    for command in &path.commands {
        match *command {
            Command::MoveTo([x, y]) => {
                builder.begin(point(x, y));
            }
            Command::LineTo([x, y]) => {
                builder.line_to(point(x, y));
            }
            Command::QuadraticTo([cx, cy], [x, y]) => {
                builder.quadratic_bezier_to(point(cx, cy), point(x, y));
            }
            Command::CubicTo([c1x, c1y], [c2x, c2y], [x, y]) => {
                builder.cubic_bezier_to(point(c1x, c1y), point(c2x, c2y), point(x, y));
            }
            Command::Close => {
                builder.end(true);
            }
        }
    }
    let lyon_path = builder.build();

    let fill_rule = match path.fill_rule {
        UiFillRule::NonZero => FillRule::NonZero,
        UiFillRule::EvenOdd => FillRule::EvenOdd,
    };
    let options = FillOptions::default()
        .with_tolerance(path.tolerance)
        .with_fill_rule(fill_rule);
    let mut geometry = VertexBuffers::<Vertex, u32>::new();
    FillTessellator::new()
        .tessellate_path(
            &lyon_path,
            &options,
            &mut BuffersBuilder::new(&mut geometry, |vertex: FillVertex| {
                let position = vertex.position();
                Vertex::new(position.x, position.y, 0.0, 0.0, 0.0, 1.0, 1.0)
            }),
        )
        .context("Lyon failed to tessellate UI path")?;

    if geometry.vertices.len() > MAX_UI_PATH_VERTICES {
        bail!(
            "tessellated UI path has {} vertices; maximum is {MAX_UI_PATH_VERTICES}",
            geometry.vertices.len()
        );
    }
    if geometry.indices.len() % 3 != 0
        || geometry
            .indices
            .iter()
            .any(|index| *index as usize >= geometry.vertices.len())
    {
        bail!("Lyon produced invalid UI path triangle indices");
    }
    if geometry
        .vertices
        .iter()
        .flat_map(|vertex| vertex.position.iter())
        .any(|coordinate| !coordinate.is_finite())
    {
        bail!("Lyon produced non-finite UI path geometry");
    }
    Ok(geometry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_rectangle_tessellates_to_indexed_triangles() {
        let path = UiPath::builder([1.0, 0.0, 0.0, 1.0])
            .move_to(10.0, 20.0)
            .line_to(90.0, 20.0)
            .line_to(90.0, 80.0)
            .line_to(10.0, 80.0)
            .close()
            .build()
            .unwrap();

        let geometry = tessellate(&path).unwrap();
        assert_eq!(geometry.vertices.len(), 4);
        assert_eq!(geometry.indices.len(), 6);
        assert!(geometry.indices.iter().all(|index| *index < 4));
        assert!(geometry
            .vertices
            .iter()
            .any(|vertex| { vertex.position[0] == 10.0 && vertex.position[1] == 20.0 }));
        assert!(geometry
            .vertices
            .iter()
            .any(|vertex| { vertex.position[0] == 90.0 && vertex.position[1] == 80.0 }));
    }

    #[test]
    fn curved_multi_contour_path_uses_fill_rule_and_stays_bounded() {
        let path = UiPath::builder([0.2, 0.4, 0.8, 1.0])
            .fill_rule(UiFillRule::NonZero)
            .tolerance(0.5)
            .move_to(0.0, 0.0)
            .cubic_to([30.0, -5.0], [70.0, -5.0], [100.0, 0.0])
            .line_to(100.0, 80.0)
            .line_to(0.0, 80.0)
            .close()
            .move_to(30.0, 25.0)
            .line_to(70.0, 25.0)
            .line_to(70.0, 55.0)
            .line_to(30.0, 55.0)
            .close()
            .build()
            .unwrap();

        let geometry = tessellate(&path).unwrap();
        assert!(!geometry.indices.is_empty());
        assert!(geometry.vertices.len() <= MAX_UI_PATH_VERTICES);
        assert_eq!(geometry.indices.len() % 3, 0);
    }

    #[test]
    fn invalid_paths_and_unbounded_inputs_are_rejected_at_build_time() {
        let unclosed = UiPath::builder([1.0; 4])
            .move_to(0.0, 0.0)
            .line_to(1.0, 0.0)
            .build();
        assert!(unclosed.is_err());

        let segment_without_contour = UiPath::builder([1.0; 4]).line_to(1.0, 0.0).close().build();
        assert!(segment_without_contour.is_err());

        let non_finite = UiPath::builder([1.0; 4])
            .move_to(f32::NAN, 0.0)
            .close()
            .build();
        assert!(non_finite.is_err());

        let too_many_commands = (0..=MAX_UI_PATH_COMMANDS)
            .fold(UiPath::builder([1.0; 4]).move_to(0.0, 0.0), |builder, _| {
                builder.line_to(1.0, 1.0)
            })
            .close()
            .build();
        assert!(too_many_commands.is_err());
    }
}

/// Maximum accepted stroke width in screen pixels.
const MAX_UI_STROKE_WIDTH: f32 = 4_096.0;
const MAX_UI_MITER_LIMIT: f32 = 64.0;

/// One stroked vector path for a renderer UI overlay.
///
/// Unlike [`UiPath`], stroke paths may contain open contours. Their geometry is
/// expanded on the CPU by Lyon and uploaded through the regular overlay pass.
#[derive(Debug, Clone)]
pub struct UiStrokePath {
    commands: Vec<Command>,
    colour: [f32; 4],
    width: f32,
    line_cap: LineCap,
    line_join: LineJoin,
    miter_limit: f32,
    tolerance: f32,
}

impl UiStrokePath {
    /// Start a new stroked path with a linear RGBA color.
    pub fn builder(colour: [f32; 4]) -> UiStrokePathBuilder {
        UiStrokePathBuilder {
            commands: Vec::new(),
            colour,
            width: 1.0,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
            miter_limit: 4.0,
            tolerance: 0.25,
        }
    }

    /// Linear RGBA stroke color.
    pub fn colour(&self) -> [f32; 4] {
        self.colour
    }
}

/// Fluent builder for a [`UiStrokePath`]. Coordinates are top-left-origin pixels.
#[derive(Debug, Clone)]
pub struct UiStrokePathBuilder {
    commands: Vec<Command>,
    colour: [f32; 4],
    width: f32,
    line_cap: LineCap,
    line_join: LineJoin,
    miter_limit: f32,
    tolerance: f32,
}

impl UiStrokePathBuilder {
    /// Begin a contour at `(x, y)`. An open preceding contour is ended here.
    pub fn move_to(mut self, x: f32, y: f32) -> Self {
        self.commands.push(Command::MoveTo([x, y]));
        self
    }

    /// Add a straight segment to `(x, y)`.
    pub fn line_to(mut self, x: f32, y: f32) -> Self {
        self.commands.push(Command::LineTo([x, y]));
        self
    }

    /// Add a quadratic Bézier segment using one control point and an endpoint.
    pub fn quadratic_to(mut self, control: [f32; 2], to: [f32; 2]) -> Self {
        self.commands.push(Command::QuadraticTo(control, to));
        self
    }

    /// Add a cubic Bézier segment using two control points and an endpoint.
    pub fn cubic_to(mut self, control1: [f32; 2], control2: [f32; 2], to: [f32; 2]) -> Self {
        self.commands.push(Command::CubicTo(control1, control2, to));
        self
    }

    /// Close the current contour back to its start point.
    pub fn close(mut self) -> Self {
        self.commands.push(Command::Close);
        self
    }

    /// Set stroke width in screen pixels. Must be finite and in `(0, 4096]`.
    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    /// Set the end cap used for open contours. Defaults to a butt cap.
    pub fn line_cap(mut self, line_cap: LineCap) -> Self {
        self.line_cap = line_cap;
        self
    }

    /// Set the join used where contour segments meet. Defaults to a miter join.
    pub fn line_join(mut self, line_join: LineJoin) -> Self {
        self.line_join = line_join;
        self
    }

    /// Set the maximum miter extent ratio. Values must be finite and in `[1, 64]`.
    pub fn miter_limit(mut self, miter_limit: f32) -> Self {
        self.miter_limit = miter_limit;
        self
    }

    /// Set the maximum curve-flattening deviation in pixels. Values must be
    /// finite and between 0.1 and 16.0 pixels; the default is 0.25 pixels.
    pub fn tolerance(mut self, tolerance: f32) -> Self {
        self.tolerance = tolerance;
        self
    }

    /// Validate and finish this path.
    pub fn build(self) -> Result<UiStrokePath> {
        if self.commands.is_empty() {
            bail!("UI stroke path must contain at least one contour");
        }
        if self.commands.len() > MAX_UI_PATH_COMMANDS {
            bail!(
                "UI stroke path has {} commands; maximum is {MAX_UI_PATH_COMMANDS}",
                self.commands.len()
            );
        }
        if self.colour.iter().any(|component| !component.is_finite()) {
            bail!("UI stroke colour must contain only finite values");
        }
        if !self.width.is_finite()
            || !(f32::MIN_POSITIVE..=MAX_UI_STROKE_WIDTH).contains(&self.width)
        {
            bail!("UI stroke width must be finite and in (0, {MAX_UI_STROKE_WIDTH}]");
        }
        if !self.miter_limit.is_finite() || !(1.0..=MAX_UI_MITER_LIMIT).contains(&self.miter_limit)
        {
            bail!("UI stroke miter limit must be finite and in [1, {MAX_UI_MITER_LIMIT}]");
        }
        if !self.tolerance.is_finite() || !(MIN_TOLERANCE..=MAX_TOLERANCE).contains(&self.tolerance)
        {
            bail!(
                "UI stroke tolerance must be finite and between {MIN_TOLERANCE} and {MAX_TOLERANCE} pixels"
            );
        }

        let mut contour_open = false;
        let mut contour_count = 0usize;
        for command in &self.commands {
            match command {
                Command::MoveTo(point) => {
                    validate_point(*point)?;
                    contour_open = true;
                    contour_count += 1;
                }
                Command::LineTo(point) => {
                    require_open_contour(contour_open)?;
                    validate_point(*point)?;
                }
                Command::QuadraticTo(control, to) => {
                    require_open_contour(contour_open)?;
                    validate_point(*control)?;
                    validate_point(*to)?;
                }
                Command::CubicTo(control1, control2, to) => {
                    require_open_contour(contour_open)?;
                    validate_point(*control1)?;
                    validate_point(*control2)?;
                    validate_point(*to)?;
                }
                Command::Close => {
                    require_open_contour(contour_open)?;
                    contour_open = false;
                }
            }
        }
        if contour_count == 0 {
            bail!("UI stroke path must contain at least one contour");
        }

        Ok(UiStrokePath {
            commands: self.commands,
            colour: self.colour,
            width: self.width,
            line_cap: self.line_cap,
            line_join: self.line_join,
            miter_limit: self.miter_limit,
            tolerance: self.tolerance,
        })
    }
}

fn build_stroke_lyon_path(commands: &[Command]) -> Path {
    let mut builder = Path::builder();
    let mut contour_open = false;
    for command in commands {
        match *command {
            Command::MoveTo([x, y]) => {
                if contour_open {
                    builder.end(false);
                }
                builder.begin(point(x, y));
                contour_open = true;
            }
            Command::LineTo([x, y]) => {
                builder.line_to(point(x, y));
            }
            Command::QuadraticTo([cx, cy], [x, y]) => {
                builder.quadratic_bezier_to(point(cx, cy), point(x, y));
            }
            Command::CubicTo([c1x, c1y], [c2x, c2y], [x, y]) => {
                builder.cubic_bezier_to(point(c1x, c1y), point(c2x, c2y), point(x, y));
            }
            Command::Close => {
                builder.end(true);
                contour_open = false;
            }
        }
    }
    if contour_open {
        builder.end(false);
    }
    builder.build()
}

/// Convert one validated stroke path into renderer triangle-list geometry.
pub(crate) fn tessellate_stroke(path: &UiStrokePath) -> Result<VertexBuffers<Vertex, u32>> {
    let lyon_path = build_stroke_lyon_path(&path.commands);
    let options = StrokeOptions::default()
        .with_line_width(path.width)
        .with_line_cap(path.line_cap)
        .with_line_join(path.line_join)
        .with_miter_limit(path.miter_limit)
        .with_tolerance(path.tolerance);
    let mut geometry = VertexBuffers::<Vertex, u32>::new();
    StrokeTessellator::new()
        .tessellate_path(
            &lyon_path,
            &options,
            &mut BuffersBuilder::new(&mut geometry, |vertex: StrokeVertex| {
                let position = vertex.position();
                Vertex::new(position.x, position.y, 0.0, 0.0, 0.0, 1.0, 1.0)
            }),
        )
        .context("Lyon failed to tessellate UI stroke path")?;

    if geometry.vertices.len() > MAX_UI_PATH_VERTICES {
        bail!(
            "tessellated UI stroke path has {} vertices; maximum is {MAX_UI_PATH_VERTICES}",
            geometry.vertices.len()
        );
    }
    if geometry.indices.len() % 3 != 0
        || geometry
            .indices
            .iter()
            .any(|index| *index as usize >= geometry.vertices.len())
    {
        bail!("Lyon produced invalid UI stroke triangle indices");
    }
    if geometry
        .vertices
        .iter()
        .flat_map(|vertex| vertex.position.iter())
        .any(|coordinate| !coordinate.is_finite())
    {
        bail!("Lyon produced non-finite UI stroke geometry");
    }
    Ok(geometry)
}

#[cfg(test)]
mod stroke_tests {
    use super::*;

    #[test]
    fn open_curved_stroke_tessellates_with_requested_caps_and_joins() {
        let path = UiStrokePath::builder([0.0, 1.0, 0.0, 1.0])
            .width(6.0)
            .line_cap(LineCap::Round)
            .line_join(LineJoin::Bevel)
            .tolerance(0.5)
            .move_to(8.0, 32.0)
            .cubic_to([20.0, 12.0], [42.0, 52.0], [56.0, 32.0])
            .build()
            .unwrap();

        let geometry = tessellate_stroke(&path).unwrap();
        assert!(!geometry.vertices.is_empty());
        assert!(!geometry.indices.is_empty());
        assert!(geometry.vertices.len() <= MAX_UI_PATH_VERTICES);
        assert_eq!(geometry.indices.len() % 3, 0);
        assert!(geometry
            .indices
            .iter()
            .all(|index| (*index as usize) < geometry.vertices.len()));
    }

    #[test]
    fn stroke_builder_rejects_unbounded_or_non_finite_styles() {
        assert!(UiStrokePath::builder([1.0; 4])
            .width(0.0)
            .move_to(0.0, 0.0)
            .build()
            .is_err());
        assert!(UiStrokePath::builder([1.0; 4])
            .width(f32::INFINITY)
            .move_to(0.0, 0.0)
            .build()
            .is_err());
        assert!(UiStrokePath::builder([1.0; 4])
            .miter_limit(f32::NAN)
            .move_to(0.0, 0.0)
            .build()
            .is_err());
        assert!(UiStrokePath::builder([1.0; 4])
            .move_to(0.0, 0.0)
            .line_to(f32::NAN, 1.0)
            .build()
            .is_err());
    }
}
