-- Bounded screen-space drawing example for the Script panel.
-- Coordinates are top-left-origin pixels; colors are linear RGBA.
draw_rect(12, 18, 80, 32, 0.1, 0.3, 0.8, 1.0)
draw_circle(150, 42, 22, 0.95, 0.35, 0.2, 1.0)
draw_line(12, 88, 92, 88, 3.0, 1.0, 0.8, 0.1, 1.0)
draw_cubic_bezier(108, 108, 128, 88, 148, 128, 168, 108, 3.0, 0.2, 0.9, 0.5, 1.0)
