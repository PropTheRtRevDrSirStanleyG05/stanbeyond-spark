# hud — UI/HUD editor with live preview (item 22)

Menus, buttons, health bars, dialogue boxes, dropdown-styled. Pure
Rust, headless; depends only on serde/serde_json/thiserror
(MIT/Apache only). No GPU, no window.

## Model

| Piece | Notes |
|---|---|
| `WidgetKind` | enum: `Button` / `Label` / `HealthBar` / `DialogueBox` / `Menu` (dropdown) |
| `Anchor` | enum: 9 positions (dropdown); `resolve(container, offset, size)` → top-left px |
| `HudWidget` | `id`, `kind`, `position` (offset from anchor), `size`, `anchor`, `z_order`, `text`, `visible` checkbox, `parent_id` (nesting), `menu_items`, `button_style`, `bar_style`, `text_align`, `font_size` (8..=72), `binding` |
| `ButtonStyle` | `Primary` / `Secondary` / `Danger` (dropdown) |
| `BarStyle` | `Solid` / `Segmented` (dropdown) |
| `TextAlign` | `Left` / `Center` / `Right` (dropdown) |
| `Layout` | widget tree (flat list + `parent_id`) + `viewport`; `draw_order()` = z-order ascending; `remove(id)` deletes children too (no orphans) |
| `HudBinding` | `variable`, optional `object_id` + `property`, `min`/`max` (default 0..100); `lookup_key()` = `object_id.property` when set, else the variable name; `fraction(value)` → 0..=1 |

## Live preview — `render_preview(&layout, &values) -> Vec<DrawRect>`

Headless render of the widget tree to draw rects (`x, y, width,
height, fill [r,g,b,a], text, z_order`), sorted by z-order. The
panel (GPUI desktop / wgpu Android) draws these rects; tests assert
on them exactly.

- Health bar: a background rect (full width) + a fill rect whose
  width = `width * fraction(bound value)`. Fill colour is green >
  50%, amber > 25%, red below. An unbound bar is full.
- **A bound bar with a MISSING value renders EMPTY (width 0)** —
  missing data must never look like full health.
- Label/button/dialogue/menu text: `{variable}` placeholders are
  replaced from `values` (integers render without decimals).
- Menu: one `menu_item` rect per item, stacked from the top.
- Children are positioned relative to their parent's rect; orphans
  fall back to the viewport. Hidden widgets produce no rects.

## Data binding

The runtime resolves each widget's `HudBinding::lookup_key()` to a
current number once per frame (from game variables, or from an
object's property via `object_id` + `property`, e.g.
`obj-boss.health`) and passes the map to `render_preview`. This crate
does not own the variable store — the app/runtime worker does; the
seam is the `HashMap<String, f32>` passed in.

## Editor seam (for the shell/editor worker)

- HUD panel: kind dropdown → `WidgetKind::all()`; anchor dropdown →
  `Anchor::all()`; style dropdowns → `ButtonStyle` / `BarStyle` /
  `TextAlign`; position/size/font-size as numeric fields; `visible`
  as a checkbox; z-order as a number field.
- Widget tree panel: `Layout.widgets` + `parent_id` (drag to nest =
  set `parent_id`); delete → `Layout::remove` (children go too).
- Binding row: variable name field + optional object id/property +
  min/max sliders; preview updates live by re-calling
  `render_preview` with the current values map.
- Project save/load: `Layout::to_json` / `from_json`.

## Tests — 11, all passing (`cargo test` in this crate)

- Widget tree serde round-trips (button + bound health bar).
- Anchor math: center → (350, 280) in 800×600; bottom-right →
  (700, 560); top-center + offset; top-left + offset.
- Health bar width follows its bound value: 100 → 200 px, 50 → 100 px,
  0 → 0 px, 250 clamps to 200 px.
- Missing bound value renders an empty bar (0 px), never full.
- Object-property binding (`obj-boss.health` = 25 → 50 px of 200).
- Preview rects match the layout math (centered 200×48 button at
  (300, 276); label text `Score: {score}` → `Score: 42`).
- Preview sorted by z-order; invisible widgets produce no rects.
- Child positioned relative to its parent (menu centered at
  (250, 200), child at +10,+10 → (260, 210)).
- Menu renders one row per item (3 items, 40 px rows in 120 px).
- `remove` deletes children too.
- Dropdowns list 5 kinds and 9 anchors.
