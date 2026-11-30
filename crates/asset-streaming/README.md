# asset-streaming — texture/mesh streaming + async shader compilation (open-world item 55)

No hitches when new art appears: textures stream in under a
per-frame budget, and shaders compile in the background behind a
placeholder. Pure data + state machines; no GPU work in this crate.

## What is here

- **`VirtualTexture` / `TexturePage` / `page_priority`** — texture
  pages (fixed tiles, e.g. 128x128 texels) at mip levels, with
  per-page residency (`Resident` / `Loading` / `Evicted`).
  `page_priority` is a pure function: invisible pages score 0,
  visible pages score `coverage + 1/(mip+1)` — visible, big on
  screen, fine mip streams first. `prioritized_load_order`
  (highest first, resident/loading excluded, ties by page id)
  and `eviction_order` (lowest priority, least-recently-used
  first) are both deterministic.
- **`StreamingScheduler`** — mip-streaming scheduler on the same
  per-frame time-budget pattern as world streaming. `run_frame
  (budget_units, loader)` drains the queue in priority order
  until the budget is spent; a page only starts when its full
  cost fits, and the front page blocks the frame (no queue
  jumping — jumping would starve high-priority pages). The
  budget is enforced headlessly with a fake loader in tests:
  each page load costs declared work units. `budget_units_for
  (Duration, units_per_ms)` converts a wall-clock frame budget
  (e.g. 2 ms) into work units for the renderer. Use
  `run_frame_with_request` when one scheduler serves several
  textures: its loader receives both the texture id and page id.
  The older `run_frame` returns `TextureIdentityRequired` rather
  than ambiguously loading pages when several textures are queued.
- **`ShaderCompiler`** — async-shader-compilation model. Jobs
  queue in the background; state machine `Queued -> Compiling ->
  Ready / Failed`, with a compile-slot limit and a per-job step
  count (slow shaders take more `poll()`s). `shader(id)` is a
  **poll, not a block**: it reads the current state and returns
  the ready shader or the fallback `PlaceholderShader` (unlit
  magenta, deliberately obvious) immediately — there is no
  thread, lock, join, or sleep anywhere in this crate. A failed
  compile stays failed (no retry storm) and keeps drawing the
  placeholder; unknown ids get the placeholder too, never a panic.

## Seam — renderer worker (your job next)

- **Textures:** per frame, update each visible page's
  `screen_coverage` / `visible` / `last_used_frame` from the
  camera, call `request_texture` for textures that need pages
  (it refreshes queued order/costs and drops pages no longer Evicted),
  then `run_frame_with_request(budget, &mut real_uploader)` where
  the real uploader receives the texture id and page id, uploads
  that page, and returns whether it finished.
  Mark pages `Loading` when queued, `Resident` when the upload
  completes, `Evicted` when you evict from the front of
  `eviction_order`. When a page is Evicted, sample the coarsest
  resident mip of that tile instead (or the placeholder texture
  if none is resident) — never sample an evicted page.
  Calibrate `units_per_ms` once per device (measure a real
  upload) and use `budget_units_for(2ms, units_per_ms)` as the
  per-frame budget; the 2 ms number is a starting default, not
  a measured constant.
- **Shaders:** drive the same state machine from a real
  background thread — queue jobs at material load, compile with
  `wgpu`/`naga` off the main thread, and resolve jobs into
  `Ready`/`Failed` exactly as `poll()` does here (same slot
  limit, same no-retry-on-failure rule). The main thread calls
  `shader(id)` per draw and binds whatever it returns. The
  `steps_remaining` / `will_fail` fields are the headless model
  of compile time and failure: the real renderer sets the
  outcome from the actual compile result, it does not read
  those fields off disk.
- **Editor worker:** a streaming panel (dropdown for the
  per-frame budget preset, read-only residency readout per
  texture, shader-job list with states) reading serialized
  `VirtualTexture` / `ShaderJob` (serde JSON — round-trip
  tested). No editor action may block on a compile or a load.

## Honest limits

- The scheduler's budget is in abstract work units, not
  measured milliseconds: the ms conversion depends on the
  renderer's measured `units_per_ms`, which this crate cannot
  know. Until the renderer measures it, the budget is a
  relative throttle, not a proven 2 ms cap.
- Page `load_cost` is derived from mip level only
  (4 / 2 / 1 units); real cost also depends on format,
  compression, and GPU upload path.
- Mesh streaming is modelled by the same scheduler + page
  pattern (a mesh chunk is a load request with a cost), but
  there is no mesh-specific type here yet: the renderer should
  reuse `StreamingScheduler` for mesh chunks and, if mesh
  chunks need their own priority (screen size of the chunk's
  bounds), add a `MeshChunk` priority function as a follow-up
  rather than overloading `page_priority`.
- The shader model simulates background compilation with
  `poll()` steps; it proves the state machine and the
  never-blocks contract, not that a real wgpu compile takes
  N ms on any device.

## Tests (14, all passing)

Page priority orders visible pages first (invisible last,
finer mip wins); eviction drops the stale low-coverage page
first, hero page last; budget enforcement (6 pages x cost 4
at budget 10 = 2/frame, 3 frames, rest deferred; front page
blocks, no queue jumping); zero budget + duplicate requests
rejected, failed loader attempts spend budget and can be
re-requested; texture requests refresh priority/cost/residency from
current frame state; duration-to-units conversion; shader jobs
complete without blocking (1000 ready-checks in < 100 ms,
polls resolve in order); slot limit serialises compiles;
failed compile falls back to the placeholder and stays failed;
serde round-trips; virtual-texture construction counts pages
and coarser mips cost less.
