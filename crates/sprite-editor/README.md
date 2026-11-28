# sprite-editor — built-in sprite editor (item 19)

Pixel-art + animation frames inside the engine. Pure Rust, headless,
zero dependencies beyond serde/serde_json/thiserror (MIT/Apache only).

## What it is

| Piece | Type | Notes |
|---|---|---|
| `PixelCanvas` | grid of `Rgba` pixels, row-major | `new(w, h, fill)`, 1..=256 px per side |
| `Palette` | named, ordered colour list | `default_16()`; `labels()` = `#rrggbb` dropdown entries |
| `Tool` | enum: `Pen` / `Eraser` / `Fill` | dropdown in the panel |
| `SpriteEditor` | canvas + palette + tool + `History` | `apply_at(x, y)` records an undo step when pixels change |
| `History` | undo/redo snapshot stacks | `undo()` / `redo()` return false when empty; a new edit clears redo |
| `Frame` / `SpriteAnimation` | ordered frames, per-frame `duration_ms`, `onion_skin` checkbox flag | `advance(dt_ms)` is deterministic, loops (or pins when `looping == false`); `frame_at(t_ms)` is pure |
| `export_png` / `export_frame_png` | hand-written PNG encoder | valid RGBA8 PNG, filter 0, stored DEFLATE blocks — no PNG/flate dependency, no GPL |
| `decode_png` | verifier for our own PNGs | rejects non-RGBA8 / compressed blocks / filtered scanlines with a clear error — NOT a general PNG reader |
| `SpriteFile` | JSON sidecar | per-frame PNG names + durations + palette name |

## Editor seam (for the shell/editor worker)

- Panel binds: tool dropdown → `Tool::all()`; palette dropdown →
  `Palette::labels()` + `SpriteEditor::select_colour(i)`; Undo/Redo
  buttons → `SpriteEditor::undo()` / `redo()`; frame list →
  `SpriteAnimation::{add_frame, remove_frame, duplicate_frame,
  move_frame}`; duration field → `Frame.duration_ms` (min 1 ms);
  onion-skin checkbox → `Frame.onion_skin`.
- Save: `export_frame_png(&anim, i)` per frame + `SpriteFile::from_animation(...).to_json()`
  as the `.sprite.json` sidecar. Load: `SpriteAnimation::from_json`
  + `decode_png` per frame file.
- Runtime texture upload: `PixelCanvas::to_rgba_bytes()` (row-major RGBA).
- The PNG encoder is intentionally uncompressed (stored blocks):
  pixel art is small; correctness > size. A compressed encoder can
  replace `zlib_stored` later without changing the API.

## Tests — 26, all passing (`cargo test` in this crate)

- Pen paints exactly one pixel; out-of-bounds paints nothing.
- Eraser restores transparency.
- Fill fills a region and stops at a barrier; same-colour fill is a no-op.
- Undo restores, redo reapplies, empty-stack undo/redo return false,
  a new edit after undo clears redo.
- Palette: 16 defaults (red at index 1), add dedupes, remove bounds-checks.
- Frames: add/remove/duplicate/move; last frame cannot be removed.
- `advance` respects per-frame durations and loops; non-looping pins
  on the last frame; `frame_at` matches `advance`.
- Export: PNG signature + IHDR dimensions; pixel-exact round-trip via
  `decode_png` (4×3 and 128×128, the latter crossing the 64 KiB stored-block
  boundary); per-frame export matches each frame; garbage rejected;
  `SpriteFile` sidecar round-trips.
