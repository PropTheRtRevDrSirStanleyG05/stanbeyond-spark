# sfx — Built-in SFX Synth + Mixer (item 7)

Pure-Rust sample synthesis: oscillator + envelope + pitch slide +
deterministic noise, rendering to PCM samples and 16-bit mono WAV
bytes. **No external audio dependencies, no audio device needed.**
Playback on a real device is the editor/app's job (feed the WAV/PCM
to the platform audio backend); this crate is the sound *source*.

## What is real

- **Synth** (`synth.rs`): `Oscillator::{Sine, Square, Triangle,
  Sawtooth, Noise}`, `Envelope` (attack/decay/sustain/release),
  `SfxParams` (freq slide start→end, duration, volume, `noise_mix`,
  seed). `render(params, sample_rate)` gives exactly
  `round(duration * sample_rate)` samples, deterministic for fixed
  params, clamped to [-1, 1].
- **Presets** (`presets.rs`): `jump` (square sweep 300→900 Hz, 0.25 s),
  `coin` (sine B5→E6 chime, 0.35 s), `explosion` (noise 0.7 + low sine
  thump, 0.8 s), `hit` (square + noise burst, 0.15 s). Each renders
  non-silent PCM of the exact expected length (pinned by test);
  explosion provably noisier than coin (zero-crossing check); jump
  provably sweeps upward in pitch.
- **Mixer** (`mixer.rs`): `Mixer { master_volume, voices }`,
  `Voice { samples, position, volume, name }`. `mix(n)` sums voices,
  applies per-voice + master volume, and hard-clamps to the
  **documented [-1, 1] ceiling** — never emits an out-of-range sample.
  `last_clipped` counts ceiling hits per call (the editor's clip
  indicator reads this). Finished voices are dropped.
- **WAV** (`wav.rs`): `write_wav(samples, sample_rate)` → 44-byte
  header + 16-bit PCM; `parse_wav_header` reads it back (pinned by
  test: magic, chunk sizes, sample values, rejection of garbage).

## Editor-UI seam (what the SFX panel binds to)

| Panel control | Type in this crate |
|---|---|
| Preset buttons (Jump / Coin / Explosion / Hit) | `sfx::{jump, coin, explosion, hit}() -> SfxParams` |
| Oscillator dropdown | `Oscillator::{Sine, Square, Triangle, Sawtooth, Noise}` |
| Freq / duration / volume / noise sliders | `SfxParams::{freq_start_hz, freq_end_hz, duration_secs, volume, noise_mix}` |
| Envelope fields | `SfxParams::envelope: Envelope { attack_secs, decay_secs, sustain_level, release_secs }` |
| Preview / render | `synth::render(&params, sample_rate) -> Vec<f32>` then `wav::write_wav(&samples, sample_rate)` for playback/export |
| Mixer master volume slider | `Mixer::master_volume`; per-voice sliders `Voice::volume` |
| Clip indicator | `Mixer::last_clipped` after each `mix(n)` call |
| Project storage | `SfxParams` / `Mixer` / `Voice` are all serde JSON |

## Honest limits

- No live audio output: this crate renders samples/WAV only. The app
  must hand the PCM to a platform backend (rodio/cpal/wgpu-audio is
  the app-wiring worker's choice, not this crate's).
- No streaming/looping voices yet: a `Voice` plays once to the end.
- No filters (low-pass etc.): explosion rumble is shaped by the
  envelope + noise mix only.
- No MP3/OGG: WAV only, by design (no deps, lossless, universal).

## Tests

`cargo test -p sfx` — 17 tests (synth 6, presets 3, mixer 5, wav 3),
all headless and deterministic.
