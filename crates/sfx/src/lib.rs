//! STANBEYOND Spark — sfx crate (launch-competitiveness item 7)
//!
//! Built-in SFX synthesiser + mixer. Pure Rust sample generation —
//! **no external audio dependencies**, no audio device needed:
//! presets render to PCM samples and to WAV bytes that any player /
//! the engine's future audio backend can consume.
//!
//! - [`synth`]: oscillator + envelope + pitch slide + deterministic
//!   noise, rendering [`synth::SfxParams`] to `Vec<f32>` PCM.
//! - [`presets`]: `jump` / `coin` / `explosion` / `hit` presets.
//! - [`mixer`]: multi-voice mixer with per-voice + master volume and
//!   a documented output ceiling.
//! - [`wav`]: 16-bit mono WAV writer + header parser (used by tests).
//!
//! Everything is deterministic (fixed-seed xorshift noise): the same
//! preset always renders the same samples. All params are serde JSON
//! for the project file.

pub mod mixer;
pub mod presets;
pub mod synth;
pub mod wav;

#[cfg(all(feature = "kira-output", not(target_family = "wasm")))]
pub mod kira_output;

pub use mixer::Mixer;
pub use presets::{coin, explosion, hit, jump};
pub use synth::{Envelope, Oscillator, SfxParams};
pub use wav::{parse_wav_header, write_wav, WavInfo};
