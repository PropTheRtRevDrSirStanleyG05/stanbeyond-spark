# regions — open-world item 51

World Partition-style region management + the world-composition
editor view.

## Model

- `Region { name, chunks: BTreeSet<ChunkId>, bounds: Option<Bounds>, children: Vec<String>, parent: Option<String> }` —
  a named set of chunks with a bounds rect; regions nest by naming
  child regions (e.g. "Valley" inside "Northlands").
- `Bounds` — inclusive chunk-coordinate rect; `from_chunks` derives
  it, `all_chunks` expands it.
- `RegionManager` — the region table: add/get/remove, sorted names,
  `region_chunks(name)`, `region_chunks_recursive(name)` (children
  included, cycle-safe). Loading a region loads its own chunks only;
  children load separately so the editor can show a parent without
  its children.

## The shared load path (the point of this crate)

`load_region(scheduler, loader, manager, name, player_world)` and
`unload_region(...)` are **the** functions both the game and the
editor use. They call only the world-streaming crate's public API
(`request_chunks` / `release_chunks` / `update`) — read-only use, the
world-streaming crate was **not** modified, and no API was missing.
`EditorView::load_region_in_editor` / `unload_region_in_editor`
delegate to those exact functions and only add view bookkeeping.

## Editor view

`EditorView` — which regions are loaded in the editor, per-region
visibility (checkbox, default visible) and lock (checkbox, default
unlocked; locked regions cannot be moved/edited but can still be
loaded/unloaded), and `list_regions(manager) -> Vec<RegionListEntry>`
(name / chunk count / loaded / visible / locked / children) as data
for the panel to render.

## Tests (7, `cargo test -p regions`)

- `region_bounds_derive_from_chunks`, `region_manager_rejects_duplicates_and_unknowns`,
  `recursive_chunks_include_children_but_not_parents`.
- `loading_a_region_loads_exactly_its_chunks` — loading "Town"
  (4 chunks) with the player far away loads exactly those 4 + the
  player's own chunk; "Valley" stays unloaded.
- `unloading_a_region_unloads_its_chunks` — after unload only the
  player's chunk remains.
- `game_and_editor_share_the_same_load_path` — the shared function
  called from a "game" context and from the "editor" context
  (`EditorView`) produce the same loaded set; unloading from the
  editor is visible through the shared scheduler.
- `editor_view_visibility_lock_and_list`.

## UI seam

- Region list rows: name / chunk count / loaded / visible checkbox /
  locked checkbox; load/unload buttons call the `EditorView`
  methods above (same path as the game).
- No region data is duplicated between game and editor: one
  `RegionManager`, one pair of load/unload functions.

## Seam / limits

- Region load/unload runs one scheduler frame per call, so with a
  tight budget a big region may defer some chunks to later frames
  (`RegionLoadReport.deferred` reports this); the caller should keep
  calling `update` (or re-call `load_region`) until `deferred` is 0
  if it needs the whole region at once.
- Regions do not own objects/entities — only chunk sets. Object
  placement inside a region is the editor's job, keyed by chunk.
