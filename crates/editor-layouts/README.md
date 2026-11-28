# editor-layouts — Editor Layouts + Live Value Tweaking (Round 5, item 44)

Detachable panels, saved layouts, and tweak-values-while-playing
sessions. Model only — no GPUI / wgpu code here; the shell worker
owns the actual panel windows and the Play loop.

## Model

### Layouts

- `Panel { id, title, dock: DockPosition, detached, width_dp,
  height_dp, visible }`. `DockPosition` is a dropdown enum:
  `Left / Right / Top / Bottom / Center / Floating`
  (`DockPosition::all()` is the dropdown order).
- `Panel::detach()` → floating, remembering the previous dock in
  `docked_at`; `attach()` restores it; `attach_to(dock)` re-attaches
  to an explicit position. Detaching twice / attaching a docked
  panel are no-ops (return `false`).
- `Layout { name, panels }` — serde JSON round-trips.
- `LayoutRegistry`: named saved layouts (`save` / `load` /
  `activate` / `delete` / `names`), serde JSON. The shell worker
  chooses where the JSON lives (project file or editor settings).
- `default_panels_for(EditorTab)`: per-tab defaults — the three
  separate editor tabs (2D viewport / 3D viewport / 3D Modeling)
  each get their own panel set, so a 2D arrangement never leaks
  into the Modeling tab (which gets `glb-search` + `rag` panels).

### Live tweaking

- `TweakSession::new(target, property, original_value,
  locked_properties)` — one object + one property. Refused with
  `TweakError::Locked` if the property is in the target's locked
  set (e.g. `asset_path`).
- Lifecycle, driven by the shell's Play loop:
  1. `begin_play()` — Play started; tweaks now apply live.
  2. `set_live(value)` — while playing only; `NotPlaying` before
     Play, `Stopped` after stop.
  3. `stop_play() -> Value` — returns the value to write back:
     the **original** (revert), unless `keep_on_stop` — the
     "keep tweaked value" checkbox — was ticked, in which case
     the live value is kept.
- `current_value()` is the live value while playing, the
  original (or kept) value after stop.

## Tests (10)

Layout serde round-trip; registry serde round-trip; panel
detach/attach restores the previous dock; `attach_to` an
explicit dock; registry activate/delete/names; per-tab default
panels differ; live tweak applies while playing and reverts on
stop (and refuses tweaks before Play, and after stop); live
tweak kept when the keep checkbox is on; tweak of a locked
property is refused (while an unlocked property on the same
target is allowed); tweak session JSON round-trip.

## Seam — shell worker (NOT built here)

| UI element | Crate API |
|---|---|
| Panel dock dropdown | `DockPosition::all()` + `label()`; store the pick in `Panel.dock` |
| Detach button / drag-out | `Panel::detach()`; render floating when `detached` |
| Re-attach | `Panel::attach()` (restores dock) or `attach_to(dock)` |
| Layout save/load dropdown | `LayoutRegistry::save/load/activate/names`; persist `to_json()` |
| Play start / stop | `TweakSession::begin_play()` / `stop_play()` — write the returned value back into the scene object |
| Inspector value field while playing | `TweakSession::set_live(value)`; on `Locked` show "property is locked" |
| "Keep tweaked value" checkbox | `TweakSession.keep_on_stop` (public field, bound to the checkbox) |
| Locked-property source | The shell/editor decides which properties are locked per target and passes the set to `TweakSession::new` |

## Honest gaps

- This crate never touches the live scene: the shell worker must
  write `set_live` values into the running object each tweak and
  write back `stop_play()`'s return value on stop. If the shell
  forgets the write-back, the revert does not happen.
- One property per session: tweaking two properties of one object
  needs two sessions (the shell can hold a `Vec<TweakSession>`).
- No undo history for tweaks beyond the single revert-on-stop;
  the keep checkbox is the only persistence.
- Locked properties are supplied by the caller — this crate has
  no opinion on which properties are locked (asset paths and
  prefab source ids are the intended examples).
