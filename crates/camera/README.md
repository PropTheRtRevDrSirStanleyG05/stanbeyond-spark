# camera — Camera System (Round 3, item 24)

Camera model + headless update math: follow / shake / zoom and
split-screen for local multiplayer. Everything is dropdown-driven and
the output is plain numbers — this crate knows nothing about wgpu, GPUI,
or the renderer.

## Model (all dropdown-friendly)

- `CameraMode` — `Follow | Fixed | Shake | Zoom` (one dropdown).
- `Camera` — `id`, `mode`, `target_id` (object-id dropdown, `None` =
  no target), `position`, `smoothing` (follow rate, 1/s), `trauma` /
  `trauma_decay` (shake energy 0.0–1.0 and its decay per second), `zoom` /
  `zoom_target` / `zoom_speed`, `viewport` (`Rect`), internal `time`.
- `SplitScreenLayout` — `Horizontal | Vertical | Grid` (one dropdown).
- `SplitScreen { layout, cameras, frame }` — 2–4 cameras sharing one
  frame for local multiplayer.

## Update

- `Camera::update(dt, target: Option<(f32, f32)>) -> ViewTransform` —
  `target` is the world position of `target_id`, looked up by the caller
  (this crate never touches the scene). Follow uses exponential
  smoothing, `pos += (target - pos) * (1 - exp(-smoothing * dt))`; zoom
  interpolates toward `zoom_target` at `zoom_speed` in every mode;
  trauma decays linearly at `trauma_decay`/s. Shake offset magnitude
  scales with `trauma²` and its direction is a deterministic hash of
  (camera id, time) — no RNG, so replays match exactly.
- `Camera::add_trauma(amount)` — clamped to 0.0–1.0 (a hit adds ~0.3,
  an explosion ~0.8).
- `ViewTransform { center_x, center_y, zoom, shake_x, shake_y, viewport }`
  — plain numbers for a caller to consume; this crate does not build a
  renderer view matrix or connect to the scene/3D renderer today.
- `SplitScreen::viewports() -> Vec<Rect>` — tiles `frame` exactly: no
  overlaps, no gaps (the last rect in each row/column absorbs float
  remainder). `Horizontal` = side-by-side columns, `Vertical` = stacked
  rows, `Grid` = 2×2; a 3-camera grid puts two on top and one full-width
  below. `SplitScreen::update_all(dt, targets)` steps every camera.
- Serde round-trips for `Camera` and `SplitScreen`.

## Intended UI seam (not wired to the renderer yet)

- Inspector: mode dropdown (`CameraMode`), target dropdown (scene
  object ids → `target_id`), smoothing / trauma / zoom number fields.
- Intended renderer integration: per frame, look up each camera's target
  position, call `update(dt, target)`, and build a view from the returned
  `ViewTransform` (centre + shake, zoom, viewport as the scissor rect).
  This 2D follow/shake/zoom model is not currently wired. The 3D renderer
  has a separate active scene-camera path; its public `RenderCamera`
  override remains perspective-only.
- Split-screen: `SplitScreen::new(layout, cameras, frame)` on entering
  local multiplayer; `update_all` per frame; each camera's `viewport`
  is its scissor/viewport rect. Layout is a `SplitScreenLayout`
  dropdown; player count is 2–4 (other counts are rejected).
- Cutscene hook: the `timeline` crate's `CameraTarget` event maps to
  `zoom_target` + a one-shot follow target for that camera.

## Tests (12, all passing)

`cargo test -p camera` — follow converges on a fixed target
(within 0.01 after 3 s at 60 fps) and is ~63% there after 0.2 s;
follow holds position with no target; shake is active while trauma
lasts and is exactly zero once trauma decays to 0; shake magnitude
scales as `trauma²` (1.0 vs 0.5 → 4:1); shake is deterministic across
identical cameras; zoom interpolates to its target (within 0.01 after
3 s, ~1.5 halfway); trauma clamps at 1.0; split-screen tiles the frame
without overlap or gaps for all 3 layouts × 2–4 cameras (area sum ==
frame area, every rect inside the frame); exact layout shapes pinned
(2-way horizontal 640×720 columns, 2-way vertical 360-tall rows, 3-way
grid with full-width bottom row, 4-way grid quadrants); bad camera
counts (1, 5) rejected; `update_all` follows each camera's own target;
serde round-trips.

## Gaps / honest limits

- 2D camera math only (centre + zoom + shake). A 3D orbit / pitch /
  yaw camera is not modelled, and this crate is not integrated with the
  3D renderer or scene-level active-camera selection.
- Shake is a deterministic pseudo-noise, not a recorded or physics-based
  trauma curve; no per-axis trauma.
- No camera collision (walls / level bounds) — follow can show outside
  the level; bounds clamping belongs in the game loop or renderer.
- Split-screen has no per-player audio focus or input routing — that is
  the `input` crate + app wiring's job.
