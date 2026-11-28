# touch-controls — Auto Touch Controls for Mobile Exports (Round 5, item 42)

On-screen joystick + buttons generated from the `input` crate's
`BindingProfile` (read-only use — this crate never mutates a
profile), plus a headless touch-state machine.

## Model

- `is_movement_action(action)`: `move` or any `move_*` action is
  movement. All movement actions collapse into ONE virtual joystick;
  every other action gets its own button.
- `generate_layout(profile, screen_width_dp, screen_height_dp) ->
  TouchLayout`:
  - Joystick (when any movement action exists): bottom-left,
    centre inset radius + 16dp from the corner.
  - Buttons: bottom-right cluster, 12dp gaps, 16dp margin.
  - Every target is at least **44dp** (`MIN_TOUCH_TARGET_DP`) on
    each side — `TouchLayout::respects_minimum_size()` checks it.
    Joystick radius 64dp, knob 28dp radius (56dp diameter).
  - `TouchLayout` is serde JSON (`to_json` / `from_json`) so an
    exported game can ship its generated layout.
- `TouchState`: headless state machine. Feed raw touch slots in
  (`touch_down(slot, x, y)` / `touch_move` / `touch_up`), read
  `action_values()` (joystick deflection → `move_*` magnitudes
  0.0–1.0; buttons → 1.0 while held) and `drain_events()` (press /
  release `TouchActionEvent`s) once per frame. Multi-touch: each
  slot is tracked independently, so a joystick thumb and a button
  thumb work at the same time. Joystick deflection is clamped to
  the unit circle with a 0.15 dead zone (`JOYSTICK_DEAD_ZONE`).

## Tests (11)

`move+jump+attack` → joystick + 2 buttons; defaults profile →
joystick + 4 buttons; no movement → no joystick; 44dp minimum
even on a 200×200 screen; positions on-screen; JSON round-trip;
joystick deflection maps to the right action magnitude
(half-right → `move_right` 0.5, full-up → `move_up` 1.0, release →
zero); deflection clamps at 1.0 and dead-zones tiny nudges;
button press/release events fire exactly once each; multi-touch
joystick + button are independent; touch outside any control
produces nothing.

## Seam — Android UI worker (NOT built here)

| UI job | Crate API |
|---|---|
| Generate the layout at export / on profile change | `generate_layout(&profile, w_dp, h_dp)` — call with the device's dp size (Android `DisplayMetrics`, NOT raw pixels) |
| Draw the controls (wgpu Android UI — NO GPUI on Android) | `TouchLayout.joystick` / `.buttons` — positions/sizes in dp; convert dp→px with the device density |
| Feed raw touch events | `TouchState::touch_down/touch_move/touch_up(slot, x_dp, y_dp)` — `slot` is the OS touch-slot id; coordinates in dp |
| Drive the game each frame | `action_values()` → feed into the same action dispatch the keyboard/gamepad path uses (`input::InputMap::action_triggered` semantics: action names, not keys); `drain_events()` for edge-triggered actions (jump) |
| Regenerate on remap | Re-run `generate_layout` when the active `BindingProfile` changes; `TouchState::set_layout` swaps it in (clears live slots) |

## Honest gaps

- No rendering in this crate — drawing, dp↔px conversion and
  OS touch plumbing are the Android UI worker's job.
- `pause` gets a button like any other action; the UI worker may
  move it to a top corner — the layout does not special-case it.
- Joystick drives only the four `move_*` directions (plus any
  custom `move_*` action names); a game with an analog "look"
  action needs a second joystick — not modelled in v0.1.
- No haptics, no per-button styling (colour/icon) — labels are
  plain action names (`"Jump"`, `"Dash Attack"`).
