# Script drawing primitives

The matching [`draw_primitives.lua`](draw_primitives.lua) and [`draw_primitives.sb`](draw_primitives.sb) files emit the same four bounded commands in the same order: a filled rectangle, a filled circle, a line, and a cubic Bézier stroke. Both use a 320×160 top-left-origin pixel area and linear RGBA colors.

Copy either file into a project's `scripts/` folder, open it in the Scripts panel, and run it. Successful output appears in the Android 2D/3D viewport panels and in the clipped 320×160 GPUI shapes-only preview. This is transient editor output, not scene geometry or a per-frame gameplay callback.
