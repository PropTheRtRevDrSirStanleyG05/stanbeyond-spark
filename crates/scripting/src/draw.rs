//! Bounded, renderer-independent 2D commands emitted by Lua and STANBEYOND Basic.
//!
//! The scripting crate owns the command data, not a GPU backend. A frame host
//! translates these values to its renderer's overlay representation.

/// Maximum commands one script engine can emit before the host drains the buffer.
pub const MAX_SCRIPT_DRAW_COMMANDS: usize = 128;
/// Absolute screen-space coordinate limit, in pixels.
pub const MAX_SCRIPT_DRAW_COORDINATE: f32 = 65_536.0;
/// Maximum stroke width accepted for a script line or curve, in pixels.
pub const MAX_SCRIPT_DRAW_STROKE_WIDTH: f32 = 4_096.0;

/// One validated screen-space drawing command, in top-left-origin pixels.
#[derive(Debug, Clone, PartialEq)]
pub enum ScriptDrawCommand {
    /// A filled axis-aligned rectangle.
    Rect {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        /// Linear RGBA components, each in `[0, 1]`.
        colour: [f32; 4],
    },
    /// A filled circle centered at `(x, y)`.
    Circle {
        x: f32,
        y: f32,
        radius: f32,
        /// Linear RGBA components, each in `[0, 1]`.
        colour: [f32; 4],
    },
    /// A straight stroked line.
    Line {
        from: [f32; 2],
        to: [f32; 2],
        width: f32,
        /// Linear RGBA components, each in `[0, 1]`.
        colour: [f32; 4],
    },
    /// A stroked cubic Bézier curve.
    CubicBezier {
        from: [f32; 2],
        control1: [f32; 2],
        control2: [f32; 2],
        to: [f32; 2],
        width: f32,
        /// Linear RGBA components, each in `[0, 1]`.
        colour: [f32; 4],
    },
}
impl ScriptDrawCommand {
    /// Validate and create a rectangle from Lua-number arguments.
    pub(crate) fn rect(args: [f64; 8]) -> Result<Self, &'static str> {
        let [x, y, width, height, r, g, b, a] = args;
        let x = bounded_coordinate(x)
            .ok_or("draw_rect coordinates must be finite and within ±65,536 pixels")?;
        let y = bounded_coordinate(y)
            .ok_or("draw_rect coordinates must be finite and within ±65,536 pixels")?;
        let width = finite_f32(width)
            .filter(|value| *value > 0.0 && *value <= MAX_SCRIPT_DRAW_COORDINATE)
            .ok_or("draw_rect width must be finite and in (0, 65,536]")?;
        let height = finite_f32(height)
            .filter(|value| *value > 0.0 && *value <= MAX_SCRIPT_DRAW_COORDINATE)
            .ok_or("draw_rect height must be finite and in (0, 65,536]")?;
        if x + width > MAX_SCRIPT_DRAW_COORDINATE || y + height > MAX_SCRIPT_DRAW_COORDINATE {
            return Err("draw_rect right and bottom edges must be at most 65,536 pixels");
        }
        let colour = validate_colour([r, g, b, a])?;
        Ok(Self::Rect {
            x,
            y,
            width,
            height,
            colour,
        })
    }

    /// Validate and create a filled circle from Lua-number arguments.
    pub(crate) fn circle(args: [f64; 7]) -> Result<Self, &'static str> {
        let [x, y, radius, r, g, b, a] = args;
        let x = bounded_coordinate(x)
            .ok_or("draw_circle center coordinates must be finite and within ±65,536 pixels")?;
        let y = bounded_coordinate(y)
            .ok_or("draw_circle center coordinates must be finite and within ±65,536 pixels")?;
        let radius = finite_f32(radius)
            .filter(|value| *value > 0.0 && *value <= MAX_SCRIPT_DRAW_COORDINATE)
            .ok_or("draw_circle radius must be finite and in (0, 65,536]")?;
        if x - radius < -MAX_SCRIPT_DRAW_COORDINATE
            || x + radius > MAX_SCRIPT_DRAW_COORDINATE
            || y - radius < -MAX_SCRIPT_DRAW_COORDINATE
            || y + radius > MAX_SCRIPT_DRAW_COORDINATE
        {
            return Err("draw_circle bounds must remain within ±65,536 pixels");
        }
        let colour = validate_colour([r, g, b, a])?;
        Ok(Self::Circle {
            x,
            y,
            radius,
            colour,
        })
    }

    /// Validate and create a line from Lua-number arguments.
    pub(crate) fn line(args: [f64; 9]) -> Result<Self, &'static str> {
        let [x1, y1, x2, y2, width, r, g, b, a] = args;
        let from = [
            bounded_coordinate(x1)
                .ok_or("draw_line coordinates must be finite and within ±65,536 pixels")?,
            bounded_coordinate(y1)
                .ok_or("draw_line coordinates must be finite and within ±65,536 pixels")?,
        ];
        let to = [
            bounded_coordinate(x2)
                .ok_or("draw_line coordinates must be finite and within ±65,536 pixels")?,
            bounded_coordinate(y2)
                .ok_or("draw_line coordinates must be finite and within ±65,536 pixels")?,
        ];
        if from == to {
            return Err("draw_line endpoints must be different");
        }
        let width = finite_f32(width)
            .filter(|value| (0.1..=MAX_SCRIPT_DRAW_STROKE_WIDTH).contains(value))
            .ok_or("draw_line width must be finite and in [0.1, 4,096]")?;
        let colour = validate_colour([r, g, b, a])?;
        Ok(Self::Line {
            from,
            to,
            width,
            colour,
        })
    }

    /// Validate and create a cubic Bézier stroke from Lua-number arguments.
    /// Argument order is start, control 1, control 2, end, width, then RGBA.
    pub(crate) fn cubic_bezier(args: [f64; 13]) -> Result<Self, &'static str> {
        let [x0, y0, c1x, c1y, c2x, c2y, x3, y3, width, r, g, b, a] = args;
        let point = |x, y| Some([bounded_coordinate(x)?, bounded_coordinate(y)?]);
        let from = point(x0, y0)
            .ok_or("draw_cubic_bezier coordinates must be finite and within ±65,536 pixels")?;
        let control1 = point(c1x, c1y)
            .ok_or("draw_cubic_bezier coordinates must be finite and within ±65,536 pixels")?;
        let control2 = point(c2x, c2y)
            .ok_or("draw_cubic_bezier coordinates must be finite and within ±65,536 pixels")?;
        let to = point(x3, y3)
            .ok_or("draw_cubic_bezier coordinates must be finite and within ±65,536 pixels")?;
        if from == control1 && from == control2 && from == to {
            return Err("draw_cubic_bezier control points must not all be identical");
        }
        let width = finite_f32(width)
            .filter(|value| (0.1..=MAX_SCRIPT_DRAW_STROKE_WIDTH).contains(value))
            .ok_or("draw_cubic_bezier width must be finite and in [0.1, 4,096]")?;
        let colour = validate_colour([r, g, b, a])?;
        Ok(Self::CubicBezier {
            from,
            control1,
            control2,
            to,
            width,
            colour,
        })
    }
}

fn finite_f32(value: f64) -> Option<f32> {
    let narrowed = value as f32;
    narrowed.is_finite().then_some(narrowed)
}

fn bounded_coordinate(value: f64) -> Option<f32> {
    finite_f32(value).filter(|value| value.abs() <= MAX_SCRIPT_DRAW_COORDINATE)
}

fn validate_colour(values: [f64; 4]) -> Result<[f32; 4], &'static str> {
    let mut colour = [0.0; 4];
    for (index, value) in values.into_iter().enumerate() {
        colour[index] = finite_f32(value)
            .filter(|component| (0.0..=1.0).contains(component))
            .ok_or("draw colours must be finite linear RGBA values in [0, 1]")?;
    }
    Ok(colour)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_rectangle_and_line_geometry_and_colours() {
        assert!(matches!(
            ScriptDrawCommand::rect([1.0, 2.0, 3.0, 4.0, 0.1, 0.2, 0.3, 1.0]).unwrap(),
            ScriptDrawCommand::Rect { .. }
        ));
        assert!(matches!(
            ScriptDrawCommand::line([1.0, 2.0, 3.0, 4.0, 2.0, 0.1, 0.2, 0.3, 1.0]).unwrap(),
            ScriptDrawCommand::Line { .. }
        ));
        assert!(matches!(
            ScriptDrawCommand::cubic_bezier([
                1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 2.0, 0.1, 0.2, 0.3, 1.0
            ])
            .unwrap(),
            ScriptDrawCommand::CubicBezier { .. }
        ));
        assert!(ScriptDrawCommand::rect([1.0, 2.0, 0.0, 4.0, 0.0, 0.0, 0.0, 1.0]).is_err());
        assert!(ScriptDrawCommand::rect([65_535.0, 2.0, 2.0, 4.0, 0.0, 0.0, 0.0, 1.0]).is_err());
        assert!(ScriptDrawCommand::line([1.0, 2.0, 1.0, 2.0, 1.0, 0.0, 0.0, 0.0, 1.0]).is_err());
        assert!(ScriptDrawCommand::line([1.0, 2.0, 3.0, 4.0, 0.01, 0.0, 0.0, 0.0, 1.0]).is_err());
        assert!(ScriptDrawCommand::rect([1.0, 2.0, 3.0, 4.0, 0.0, 0.0, 1.1, 1.0]).is_err());
        assert!(
            ScriptDrawCommand::line([f64::NAN, 2.0, 3.0, 4.0, 1.0, 0.0, 0.0, 0.0, 1.0]).is_err()
        );
        assert!(ScriptDrawCommand::cubic_bezier([
            0.0, 0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 1.0, 0.0, 0.0, 0.0, 1.0
        ])
        .is_ok());
        assert!(ScriptDrawCommand::cubic_bezier([
            0.0, 0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 0.01, 0.0, 0.0, 0.0, 1.0
        ])
        .is_err());
        assert!(ScriptDrawCommand::cubic_bezier([
            0.0, 0.0, 1.0, 2.0, 3.0, 4.0, 65_537.0, 6.0, 1.0, 0.0, 0.0, 0.0, 1.0
        ])
        .is_err());
        assert!(ScriptDrawCommand::cubic_bezier([
            0.0,
            0.0,
            f64::INFINITY,
            2.0,
            3.0,
            4.0,
            5.0,
            6.0,
            1.0,
            0.0,
            0.0,
            0.0,
            1.0
        ])
        .is_err());
        assert!(ScriptDrawCommand::cubic_bezier([
            0.0,
            0.0,
            1.0,
            2.0,
            3.0,
            4.0,
            5.0,
            6.0,
            1.0,
            0.0,
            f64::NAN,
            0.0,
            1.0
        ])
        .is_err());
        assert!(ScriptDrawCommand::cubic_bezier([
            1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 0.0, 0.0, 0.0, 1.0
        ])
        .is_err());
    }

    #[test]
    fn validates_bounded_filled_circle_geometry_and_colours() {
        assert!(matches!(
            ScriptDrawCommand::circle([10.0, 20.0, 5.0, 0.1, 0.2, 0.3, 1.0]).unwrap(),
            ScriptDrawCommand::Circle {
                x: 10.0,
                y: 20.0,
                radius: 5.0,
                ..
            }
        ));
        assert!(ScriptDrawCommand::circle([0.0, 0.0, 65_536.0, 0.0, 0.0, 0.0, 1.0]).is_ok());
        assert!(ScriptDrawCommand::circle([1.0, 2.0, 0.0, 0.0, 0.0, 0.0, 1.0]).is_err());
        assert!(ScriptDrawCommand::circle([1.0, 2.0, -1.0, 0.0, 0.0, 0.0, 1.0]).is_err());
        assert!(ScriptDrawCommand::circle([f64::NAN, 2.0, 1.0, 0.0, 0.0, 0.0, 1.0]).is_err());
        assert!(ScriptDrawCommand::circle([65_535.0, 2.0, 2.0, 0.0, 0.0, 0.0, 1.0]).is_err());
        assert!(ScriptDrawCommand::circle([-65_535.0, 2.0, 2.0, 0.0, 0.0, 0.0, 1.0]).is_err());
        assert!(ScriptDrawCommand::circle([1.0, 2.0, 1.0, 0.0, 0.0, f64::NAN, 1.0]).is_err());
    }
}
