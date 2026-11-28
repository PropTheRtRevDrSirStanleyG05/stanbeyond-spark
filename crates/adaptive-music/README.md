# adaptive-music — Adaptive Music

Round 5, item 41. Music layers shifting with gameplay state. Headless:
this crate computes volumes; it plays no audio.

## API

- `GameplayState` — `Calm | Explore | Combat | Boss` (dropdown).
- `LayerKind` — `Drums | Bass | Melody | Ambience` (dropdown, one stem).
- `Layer { kind, states, target_volume, crossfade_seconds }` — the
  states a stem plays in (dropdown multi-select), how loud (0.0–1.0),
  how fast it fades (seconds; 0.0 = instant).
- `MusicSet { name, layers }` — layers in **priority order**: the
  first matching layer per stem kind wins
  (`MusicSet::default_set()` puts a boss-only drums layer above the
  combat drums layer, so boss drums beat combat drums).
  `targets(state)` returns per-stem target volumes (unmatched stems
  get 0.0). `validate()` rejects empty sets, stateless layers,
  out-of-range volumes and negative fades.
- `Mixer` — headless runtime. `update(state, dt)` returns
  `MixerOutput { volumes, crossfade_progress, state }`. Volumes glide
  **linearly** from their value at the state change to the new target
  over each stem's crossfade time; a stem fading *out* uses the
  outgoing layer's crossfade time, so nothing cuts instantly on exit.
  `crossfade_progress` is 0.0 just after a state change and 1.0 when
  settled (it tracks the longest active fade).
- Serde round-trips via `MusicSet::to_json / from_json`.

## SFX seam (sfx worker)

The sfx crate owns the real mixer: it should hold one `Mixer` per
music set, call `update` once per frame with the current gameplay
state (driven by the dialogue/quest system or the game code — calm in
menus, explore while roaming, combat on aggro, boss on boss fights),
and set each stem's gain from `MixerOutput.volumes` every frame. The
stems themselves are audio assets (loops) owned by the project, not
by this crate — this crate never loads or decodes audio. If the sfx
mixer cannot run per-frame updates, the fallback is to call `update`
with the accumulated `dt` on state change only; volumes will still
land on the right targets, just without the smooth glide in between.

## Tests (6)

`cargo test -p adaptive-music` — combat raises drums+bass and lowers
ambience to 0 while calm has ambience 0.7 and no drums; boss drums
(0.95) beat combat drums (0.8) by priority; crossfade interpolates
over the configured time (drums ~0.4 halfway through a 1.5 s fade,
settled at 0.8 with progress 1.0); layer conditions evaluate in
priority order (reordering two melody layers flips the explore
volume); serde round-trip; invalid sets rejected.
