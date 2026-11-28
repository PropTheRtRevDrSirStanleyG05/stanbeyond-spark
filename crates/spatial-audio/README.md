# spatial-audio — Spatial Audio + Reverb Zones (launch item 31)

3D positional sound as pure functions over plain data. No audio
device, no samples: this crate computes the mix the audio backend
applies.

## What it does

- `Listener { position, forward, up }` (usually the camera / player
  head) and `SoundSource { name, position, base_volume, falloff,
  reference_distance, max_distance, omnidirectional }`.
- `FalloffCurve` (dropdown: Linear / Inverse / Exponential):
  `attenuation(distance, ref, max)` — Linear `1 − (d−ref)/(max−ref)`,
  Inverse `ref/d`, Exponential `(ref/d)²`. Full volume at/below
  `ref`, silent at/beyond `max`, for all three curves.
- `source_mix(source, listener)` → `SourceMix { volume, pan,
  distance }`. Volume = base × attenuation; pan = the source
  direction's component along the listener's right vector (+1 hard
  right, −1 hard left, 0 ahead/behind/overhead/centre).
- `ReverbZone { name, center, half_extents, reverb }` with
  `ReverbParams { decay_seconds, wet_level }`. `reverb_for` returns
  the first containing zone (list order = editor order); `None`
  outside every zone. `apply_reverb(volume, zone)` splits dry/wet
  (`wet = volume × wet_level`). `spatial_mix` is the one-call
  per-source-per-frame mix including the zone name.

## Audio-backend seam (SFX / audio worker)

The audio backend (or the SFX mixer in `crates/sfx`) calls
`spatial_mix` per source per frame and applies `volume`/`pan` to
the voice, mixing `dry` to the direct bus and `wet` through a
reverb unit configured with the zone's `decay_seconds` /
`wet_level`. When the listener crosses a zone boundary the zone
name changes — crossfade the wet level over ~0.5 s instead of
switching abruptly (the backend owns the crossfade; this crate
reports the instantaneous value). `decay_seconds` is a parameter
for the backend's reverb unit, not a computed impulse response.

## Editor seam (UI worker)

- Per source: falloff dropdown (`FalloffCurve::dropdown_options`),
  `reference_distance` / `max_distance` sliders, `base_volume`
  slider, `omnidirectional` checkbox (UI/music sources).
- Reverb zones: place like any other box region (centre +
  half-extents), with `decay_seconds` and `wet_level` sliders.
  Zones are an ordered list — first match wins, so the list order
  in the editor is the priority order.

## Tests

`cargo test -p spatial-audio` — 5 tests: pan follows position
(ahead 0, right +1, left −1, behind 0, 45° front-right
1/√2, at-listener centre/full), volume follows distance (near >
far, ahead = behind, silent beyond max, base-volume scaling,
omnidirectional ignores distance), falloff curves match their
formulas at sample distances (linear 0.5 @ 6 m, inverse 0.5 @ 2 m
/ 0.25 @ 4 m, exponential 0.25 @ 2 m / 0.0625 @ 4 m; ordering
exponential < inverse < linear at 5 m), reverb applies only inside
the zone (60/40 dry/wet split, fully dry outside, boundary
inclusive, first overlapping zone wins), serde round-trips
(including `"exponential"` enum spelling).

## Known gaps

- Stereo pan only: no HRTF / binaural, no elevation cue, no
  Doppler, no occlusion (sound through walls is not muffled —
  that needs a raycast against the physics world, a future seam
  with the physics worker).
- Reverb is a parameter set, not a generated impulse response; the
  backend supplies the actual reverb algorithm.
- No distance-based low-pass (air absorption) yet.
