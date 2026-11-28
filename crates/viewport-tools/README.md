# viewport-tools — Viewport Productivity (Round 3, item 26)

Command palette (Ctrl+K), grid snap, align / distribute, and layers
with lock / hide. All four tools are pure, headless models over plain
data — the editor owns the keybinding, the popup, the checkboxes, and
the panels; this crate owns the rules.

## Command palette

- `Command { id, title, keywords, action, category }`;
  `CommandAction` is the stable contract between palette and editor
  (`NewObject`, `DeleteObject`, `SaveProject`, `Play`, `ToggleGridSnap`,
  `AlignLeft`, …, `Custom(String)` for editor-added commands).
- `CommandRegistry::with_defaults()` — the 17 built-in commands.
  `register()` rejects duplicate ids.
- `CommandRegistry::search(query) -> Vec<&Command>` — case-insensitive
  substring search, ranked highest first: exact title (100) >
  title starts-with (80) > exact keyword (70) > title contains (60) >
  keyword contains (40); ties break by title, so results are
  deterministic. Empty / blank queries match nothing (the palette
  shows its editor-owned default list instead).

## Grid snap

- `GridSnap { cell, enabled }` — `cell` from a dropdown (8 / 16 / 32 /
  64), `enabled` from a checkbox. `new(cell)` rejects non-positive cells.
- `snap(value)`, `snap_point(x, y)`, `snap_rect(r)` — round-half-away
  to the nearest multiple of `cell`; disabled passes values through
  untouched; `snap_rect` moves the corner and keeps the size.

## Align / distribute (pure functions over `Rect`)

- `align_left`, `align_right`, `align_top`, `align_bottom` — all edges
  to the extreme edge. `align_center_x` / `align_center_y` — all
  centres onto the centre of the group's bounding box.
- `distribute_horizontal` / `distribute_vertical` — sort by position,
  keep the first and last fixed, space the rest evenly
  (`step = (last - first) / (n - 1)`). Fewer than 3 rects: unchanged.
- All take `&[Rect]` and return a new `Vec<Rect>` in the same order
  (distribute returns sorted order); empty input is safe everywhere.

## Layers

- `Layer { id, name, locked, hidden }`; `LayerSet { layers,
  object_layer: HashMap<object_id, layer_id> }`.
- `assign(object, layer)` (unknown layer rejected),
  `layer_of(object)`, `objects_in_layer(layer, all)`.
- `check_editable(object)` — `Err(LayerLocked)` when the object's
  layer is locked, `Err(UnknownObject)` when unassigned. The editor
  calls this before applying any move / rename / delete on a selection.
- `visible_objects(all)` — objects on non-hidden layers, in input
  order; unassigned objects are listed (they belong to no hidden layer).
- Serde round-trips for `CommandRegistry` and `LayerSet`.

## UI seam (for the editor / shell worker)

- Palette: bind Ctrl+K to open the palette popup, feed keystrokes to
  `registry.search(query)`, render the ranked list, and dispatch the
  chosen command's `CommandAction` to the editor's existing handlers.
  Add editor-specific commands with `register()` / `Custom(id)`.
- Snap: checkbox → `GridSnap.enabled`, dropdown → `cell`; apply
  `snap_point` on object drag / placement, `snap_rect` on resize.
- Align/distribute: toolbar buttons map 1:1 to the functions over the
  current selection's rects; write the returned rects back to the
  objects (through `check_editable` first — locked layers refuse).
- Layers panel: one row per `Layer` with lock / hide checkboxes;
  `visible_objects` drives the viewport object listing; hidden layers
  are skipped by selection and rendering.

## Tests (9, all passing)

`cargo test -p viewport-tools` — palette search ranks exact matches
first (`"play"` → Play; `"align"` → the three align commands in title
order; keyword `"clone"` → Duplicate; case-insensitive; no-match and
blank queries empty); keyword-exact beats title-contains for `"snap"`;
duplicate command id rejected; snap rounds correctly (7.9→0, 8.0→16,
24→32, negatives, point (20,37)→(16,32), disabled passes through,
`BadGridCell` on 0 / negative); align produces the exact expected
rects for all six operations (including bounding-box centres); distribute
produces the exact expected rects (0/30/100 → 0/50/100; input order
irrelevant; <3 rects unchanged); locked-layer edit refused (locked →
`LayerLocked`, unassigned → `UnknownObject`, bad layer / duplicate
layer rejected); hidden-layer objects excluded from listings
(unassigned objects still listed); serde round-trips.

## Gaps / honest limits

- The palette has no fuzzy matching (no typo tolerance, no
  subsequence scoring) — plain substring ranking only.
- No multi-object snap preview / snap-to-object (edges / centres of
  other objects) — grid snap only.
- Distribute spaces left/top edges evenly, not gaps between rects
  (equal gaps need a separate `distribute_gaps` — not built).
- Layers have no ordering / z-index field yet — draw order is the
  scene's object order; add a layer `order` field when the renderer
  needs layer-based draw sorting.
