//! Optional native device output backed by Kira/CPAL.
//!
//! This adapter deliberately accepts Spark's existing mono `f32` PCM and
//! generated SFX. It does not enable Kira's file decoders or change the
//! default headless build.

use kira::{
    sound::static_sound::{StaticSoundData, StaticSoundHandle, StaticSoundSettings},
    AudioManager, AudioManagerSettings, DefaultBackend, Frame,
};
use thiserror::Error;

use crate::synth::{self, SfxParams};

/// Errors produced while preparing or starting native SFX playback.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum KiraOutputError {
    #[error("sample rate must be greater than zero")]
    InvalidSampleRate,
    #[error("sample buffer must not be empty")]
    EmptySampleBuffer,
    #[error("Kira audio backend error: {0}")]
    Backend(String),
}

/// Live native audio output for Spark-generated and existing PCM samples.
///
/// Construction opens the platform's default audio device and can fail when
/// no suitable device is available. Keep this behind the `kira-output`
/// feature so headless/server builds do not acquire an audio-device runtime.
pub struct KiraAudioOutput {
    manager: AudioManager<DefaultBackend>,
}

impl KiraAudioOutput {
    /// Open the default native output device.
    pub fn new() -> Result<Self, KiraOutputError> {
        let manager = AudioManager::<DefaultBackend>::new(AudioManagerSettings::default())
            .map_err(|error| KiraOutputError::Backend(error.to_string()))?;
        Ok(Self { manager })
    }

    /// Render and play Spark SFX parameters at the requested sample rate.
    pub fn play_sfx(
        &mut self,
        params: &SfxParams,
        sample_rate: u32,
    ) -> Result<StaticSoundHandle, KiraOutputError> {
        let samples = synth::render(params, sample_rate);
        self.play_pcm(&samples, sample_rate)
    }

    /// Play a mono `f32` PCM buffer and return Kira's handle for playback
    /// control (volume, panning, pause/resume, or stop).
    pub fn play_pcm(
        &mut self,
        samples: &[f32],
        sample_rate: u32,
    ) -> Result<StaticSoundHandle, KiraOutputError> {
        let sound = pcm_to_sound_data(samples, sample_rate)?;
        self.manager
            .play(sound)
            .map_err(|error| KiraOutputError::Backend(error.to_string()))
    }
}

fn pcm_to_sound_data(
    samples: &[f32],
    sample_rate: u32,
) -> Result<StaticSoundData, KiraOutputError> {
    if sample_rate == 0 {
        return Err(KiraOutputError::InvalidSampleRate);
    }
    if samples.is_empty() {
        return Err(KiraOutputError::EmptySampleBuffer);
    }

    // Spark's mixer already clamps its output. Sanitize external PCM as well
    // so NaN/Inf and out-of-range values cannot leak into the device backend.
    let frames = samples
        .iter()
        .map(|sample| {
            let safe_sample = if sample.is_finite() {
                sample.clamp(-1.0, 1.0)
            } else {
                0.0
            };
            Frame::from_mono(safe_sample)
        })
        .collect::<Vec<_>>();

    Ok(StaticSoundData {
        sample_rate,
        frames: frames.into(),
        settings: StaticSoundSettings::default(),
        slice: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_is_converted_to_stereo_frames_and_sanitized() {
        let sound = pcm_to_sound_data(&[0.25, f32::NAN, 2.0, -2.0], 48_000).unwrap();

        assert_eq!(sound.sample_rate, 48_000);
        assert_eq!(sound.num_frames(), 4);
        assert_eq!(sound.frames[0].left, 0.25);
        assert_eq!(sound.frames[0].right, 0.25);
        assert_eq!(sound.frames[1].left, 0.0);
        assert_eq!(sound.frames[1].right, 0.0);
        assert_eq!(sound.frames[2].left, 1.0);
        assert_eq!(sound.frames[3].left, -1.0);
    }

    #[test]
    fn rejects_invalid_pcm_inputs() {
        assert_eq!(
            pcm_to_sound_data(&[0.0], 0).unwrap_err(),
            KiraOutputError::InvalidSampleRate
        );
        assert_eq!(
            pcm_to_sound_data(&[], 48_000).unwrap_err(),
            KiraOutputError::EmptySampleBuffer
        );
    }
}
