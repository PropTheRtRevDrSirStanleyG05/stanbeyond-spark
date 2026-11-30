# sfx — Built-in SFX Synth + Mixer (item 7)

Pure-Rust sample synthesis: oscillator + envelope + pitch slide +
deterministic noise, rendering to PCM samples and 16-bit mono WAV
bytes. The default build stays headless and does not need an audio device.
An opt-in native `kira-output` feature adds live playback of generated or
existing mono PCM through Kira/CPAL.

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

## Optional live output

- Enable with `cargo test -p sfx --features kira-output` or by enabling the
  `kira-output` Cargo feature in a native application. `KiraAudioOutput::new`
  opens the default device; `play_sfx` renders and plays a preset/parameter
  set, while `play_pcm` plays an existing mono `f32` buffer. Both playback
  methods return Kira handles for pause, stop, volume, and panning control.
- The feature is disabled by default, native-only, and uses Kira 0.12.6 with
  its default features disabled. Kira file decoders (including Symphonia)
  are not enabled, so this first slice adds device output, not asset decoding
  or streaming. On Linux, building the CPAL backend requires ALSA development
  headers (for example, the platform's `libasound2-dev` package).
- The app's separate `native-audio` feature forwards to `kira-output` and
  exposes `PlaySession::new_with_native_audio`. It plays enabled
  `on_start` / `always` / `play_sound` rows only when `action_arg` is exactly
  one built-in preset name (`jump`, `coin`, `explosion`, or `hit`). The normal
  `PlaySession::new` stays headless.
- The editor's `native-audio-preview` feature adds Jump / Coin / Explosion / Hit
  preview buttons to the GPUI viewport panel; the app's `native-audio` feature
  forwards to it. The editor opens and retains the native output manager only
  after the first preview click. This is an explicit SFX preview seam, not
  general gameplay audio routing or a general event dispatcher.
- File paths such as `sounds/coin.wav`, other event triggers/conditions,
  asset decoding and streaming are intentionally not interpreted by this
  first route; Kira's decoder features remain disabled. The controls and native
  feature can be compile-tested without a device, but audible physical-device
  output and Android support have not been verified in the cloud test
  environment.

## Honest limits

- No streaming/looping voices yet: a `Voice` plays once to the end.
- No filters (low-pass etc.): explosion rumble is shaped by the
  envelope + noise mix only.
- No MP3/OGG: WAV only, by design (no deps, lossless, universal).
- No WASM/browser output path from this adapter; target support must be
  validated separately before claiming mobile or web parity.

## Tests

`cargo test -p sfx` — 28 tests, headless and deterministic.
`cargo test -p sfx --features kira-output` — 30 tests, including the two
PCM-to-Kira conversion/sanitization tests. These prove buffer preparation,
not audible physical-device playback.
