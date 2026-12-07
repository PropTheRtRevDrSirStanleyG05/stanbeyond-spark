//! Video audio: extraction contract, PCM track, and the sync layer that
//! drives an audio sink from the playback session clock.
//!
//! The video crate never opens an audio device itself. A decoder that can
//! supply audio implements [`VideoAudioSource`] (the native FFmpeg CLI
//! decoder does); the host supplies an [`AudioSink`]. [`VideoAudioSync`]
//! translates [`VideoPlayer`] state into sink calls — play at the session
//! playhead, pause/resume with the transport, reposition on seek, stop on
//! stop/finish — so audio stays locked to the same clock as the frames.
//!
//! The Kira-backed sink lives behind the `native-audio` feature (native
//! targets only): [`KiraAudioSink`] wraps the existing `sfx` crate's
//! [`KiraAudioOutput`](sfx::kira_output::KiraAudioOutput) (`play_pcm`) and
//! drives its handle with `seek_to` / pause / resume / stop /
//! `set_loop_region`. Volume is the honest exception: kira 0.12.6's public
//! `StaticSoundHandle` exposes no per-sound volume control (volume lives
//! in `StaticSoundSettings` at play time, which `sfx`'s `play_pcm` does
//! not parameterize), so this sink plays at full volume and `set_volume`
//! only records the value. A host that needs volume must route through
//! a sink that owns its sound settings; the sync logic itself is
//! backend-independent and fully testable with a mock sink.

use super::{VideoError, VideoPlayer};

/// One decoded audio track: mono `f32` PCM at a fixed sample rate.
///
/// Mono is deliberate: video audio in this engine is a cutscene/dialogue
/// track, not positional audio; the sink up-mixes to stereo at the device
/// (Kira's `Frame::from_mono`). Values are expected in `-1.0..=1.0`;
/// extraction clamps them.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioTrack {
    pub sample_rate: u32,
    pub samples: Vec<f32>,
}

impl AudioTrack {
    pub fn new(sample_rate: u32, samples: Vec<f32>) -> Self {
        Self {
            sample_rate,
            samples,
        }
    }

    /// Duration in seconds (0 when the sample rate is 0 or empty).
    pub fn duration_secs(&self) -> f32 {
        if self.sample_rate == 0 || self.samples.is_empty() {
            return 0.0;
        }
        self.samples.len() as f32 / self.sample_rate as f32
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Largest absolute sample value (0.0 for an empty track).
    pub fn peak(&self) -> f32 {
        self.samples
            .iter()
            .fold(0.0f32, |peak, sample| peak.max(sample.abs()))
    }

    /// True when every sample is within `threshold` of silence.
    pub fn is_silent(&self, threshold: f32) -> bool {
        self.peak() <= threshold
    }

    /// The samples covering `[start_secs, end_secs)`, clamped to the track.
    pub fn samples_in_range(&self, start_secs: f32, end_secs: f32) -> &[f32] {
        if self.sample_rate == 0 || self.samples.is_empty() {
            return &[];
        }
        let start = (start_secs.max(0.0) * self.sample_rate as f32) as usize;
        let end = (end_secs.max(0.0) * self.sample_rate as f32) as usize;
        let start = start.min(self.samples.len());
        let end = end.clamp(start, self.samples.len());
        &self.samples[start..end]
    }
}

/// A decoder that can also supply the file's audio track.
///
/// This is deliberately separate from [`super::VideoDecoder`] so the
/// existing trait — and every backend implementing it — stays stable.
/// Decoders without audio simply do not implement this trait; the sync
/// layer treats a missing track as silent video.
pub trait VideoAudioSource {
    /// Decode the whole audio track to mono PCM. Returns `Ok(None)` when
    /// the file has no audio stream. Callers should cache the result:
    /// extraction re-runs ffmpeg each call.
    fn extract_audio_track(&mut self) -> Result<Option<AudioTrack>, VideoError>;
    /// True when the open file has an audio stream.
    fn has_audio(&self) -> bool;
}

/// The audio output a [`VideoAudioSync`] drives. One method per transport
/// action; `play` must (re)start the track at `start_offset_secs` with
/// the given volume, replacing any sound this sink is already playing.
pub trait AudioSink {
    fn play(
        &mut self,
        track: &AudioTrack,
        start_offset_secs: f32,
        volume: f32,
        loop_play: bool,
    ) -> Result<(), VideoError>;
    fn pause(&mut self);
    fn resume(&mut self);
    fn stop(&mut self);
    fn set_volume(&mut self, volume: f32);
    fn is_playing(&self) -> bool;
}

/// Drives an [`AudioSink`] from a [`VideoPlayer`]'s state, so audio and
/// video share one clock: the session playhead.
///
/// Call [`VideoAudioSync::sync`] once per tick with the session's player
/// (after `session.step`). Seek jumps bigger than 0.25 s reposition the
/// sink; smaller drift is left to the sink's own clock, which avoids
/// re-triggering playback every frame. Loop wrap is a seek jump, so the
/// audio restarts at 0 with the video.
pub struct VideoAudioSync<S: AudioSink> {
    sink: S,
    track: Option<AudioTrack>,
    playing: bool,
    paused: bool,
    last_position: f32,
    last_volume: f32,
    last_loop: bool,
}

/// A playhead jump larger than this is treated as a seek and repositions
/// the audio sink. Below it, the sink's clock is trusted.
pub const AUDIO_SEEK_JUMP_THRESHOLD_SECS: f32 = 0.25;

impl<S: AudioSink> VideoAudioSync<S> {
    pub fn new(sink: S) -> Self {
        Self {
            sink,
            track: None,
            playing: false,
            paused: false,
            last_position: 0.0,
            last_volume: f32::NAN,
            last_loop: false,
        }
    }

    /// Attach the track to play. Any sound currently playing is stopped.
    pub fn attach_track(&mut self, track: AudioTrack) {
        if self.playing || self.paused {
            self.sink.stop();
        }
        self.track = Some(track);
        self.playing = false;
        self.paused = false;
        self.last_position = 0.0;
        self.last_volume = f32::NAN;
    }

    pub fn detach_track(&mut self) {
        if self.playing || self.paused {
            self.sink.stop();
        }
        self.track = None;
        self.playing = false;
        self.paused = false;
    }

    pub fn has_track(&self) -> bool {
        self.track.is_some()
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Stop audio now (e.g. the preview was closed). Idempotent.
    pub fn stop(&mut self) {
        if self.playing || self.paused {
            self.sink.stop();
        }
        self.playing = false;
        self.paused = false;
    }

    /// Mirror the player's state into the sink. Returns the first sink
    /// error, if any; the sync state is still updated so a later tick
    /// can recover.
    pub fn sync(&mut self, player: &VideoPlayer) -> Result<(), VideoError> {
        if self.track.is_none() {
            if self.playing || self.paused {
                self.sink.stop();
                self.playing = false;
                self.paused = false;
            }
            return Ok(());
        }
        // Borrow the track separately from the sink so neither is cloned
        // per tick (tracks can be tens of megabytes of PCM).
        let track = self.track.as_ref().expect("track checked above");
        let volume = player.asset.volume;
        let loop_play = player.asset.loop_video;
        match player.state {
            super::PlaybackState::Playing => {
                if self.paused {
                    if (player.position_secs - self.last_position).abs()
                        > AUDIO_SEEK_JUMP_THRESHOLD_SECS
                        || loop_play != self.last_loop
                    {
                        self.sink
                            .play(track, player.position_secs, volume, loop_play)?;
                        self.paused = false;
                        self.playing = true;
                    } else {
                        if volume != self.last_volume {
                            self.sink.set_volume(volume);
                        }
                        self.sink.resume();
                        self.paused = false;
                        self.playing = true;
                    }
                } else if !self.playing {
                    self.sink
                        .play(track, player.position_secs, volume, loop_play)?;
                    self.playing = true;
                } else if (player.position_secs - self.last_position).abs()
                    > AUDIO_SEEK_JUMP_THRESHOLD_SECS
                    || loop_play != self.last_loop
                {
                    // Seek, loop wrap, or loop-mode change: restart at the new head.
                    self.sink
                        .play(track, player.position_secs, volume, loop_play)?;
                } else if volume != self.last_volume {
                    self.sink.set_volume(volume);
                }
                self.last_position = player.position_secs;
                self.last_volume = volume;
                self.last_loop = loop_play;
                Ok(())
            }
            super::PlaybackState::Paused => {
                if self.playing {
                    self.sink.pause();
                    self.playing = false;
                    self.paused = true;
                    self.last_position = player.position_secs;
                }
                Ok(())
            }
            super::PlaybackState::Stopped | super::PlaybackState::Finished => {
                if self.playing || self.paused {
                    self.sink.stop();
                    self.playing = false;
                    self.paused = false;
                }
                self.last_position = player.position_secs;
                Ok(())
            }
        }
    }
}

/// Kira-backed [`AudioSink`] over the existing `sfx` audio path.
///
/// Requires the `native-audio` feature (native targets only). Construction
/// opens the platform's default audio device and fails when none is
/// available — hosts should construct it lazily (e.g. when the user
/// first opens a video preview with audio), never at editor startup.
#[cfg(all(feature = "native-audio", not(target_family = "wasm")))]
pub struct KiraAudioSink {
    output: sfx::kira_output::KiraAudioOutput,
    handle: Option<kira::sound::static_sound::StaticSoundHandle>,
    volume: f32,
}

#[cfg(all(feature = "native-audio", not(target_family = "wasm")))]
impl KiraAudioSink {
    pub fn new() -> Result<Self, VideoError> {
        let output = sfx::kira_output::KiraAudioOutput::new()
            .map_err(|error| VideoError::Decoder(format!("audio output unavailable: {error}")))?;
        Ok(Self {
            output,
            handle: None,
            volume: 1.0,
        })
    }

    fn stop_handle(&mut self) {
        if let Some(mut handle) = self.handle.take() {
            handle.stop(kira::Tween::default());
        }
    }
}

#[cfg(all(feature = "native-audio", not(target_family = "wasm")))]
impl AudioSink for KiraAudioSink {
    fn play(
        &mut self,
        track: &AudioTrack,
        start_offset_secs: f32,
        volume: f32,
        loop_play: bool,
    ) -> Result<(), VideoError> {
        self.stop_handle();
        if track.is_empty() || track.sample_rate == 0 {
            return Err(VideoError::Decoder(
                "cannot play an empty audio track".to_string(),
            ));
        }
        let mut handle = self
            .output
            .play_pcm(&track.samples, track.sample_rate)
            .map_err(|error| VideoError::Decoder(format!("audio playback failed: {error}")))?;
        let offset = start_offset_secs.clamp(0.0, track.duration_secs());
        if offset > 0.0 {
            handle.seek_to(offset as f64);
        }
        if loop_play {
            handle.set_loop_region(0.0..);
        }
        // No per-sound volume on kira 0.12's public handle (see the
        // module docs): playback is at full volume; `volume` is
        // recorded for the sync layer.
        self.volume = volume;
        self.handle = Some(handle);
        Ok(())
    }

    fn pause(&mut self) {
        if let Some(handle) = self.handle.as_mut() {
            handle.pause(kira::Tween::default());
        }
    }

    fn resume(&mut self) {
        if let Some(handle) = self.handle.as_mut() {
            handle.resume(kira::Tween::default());
        }
    }

    fn stop(&mut self) {
        self.stop_handle();
    }

    fn set_volume(&mut self, volume: f32) {
        // Records only: kira 0.12's public handle has no per-sound
        // volume control (see the module docs). The next `play` still
        // starts at full volume.
        self.volume = volume;
    }

    fn is_playing(&self) -> bool {
        self.handle.as_ref().is_some_and(|handle| {
            handle.state() == kira::sound::PlaybackState::Playing
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PlaybackState, VideoAsset, VideoPlayer};

    /// Records every sink call so sync transitions are exactly assertable.
    #[derive(Debug, Default)]
    pub struct MockAudioSink {
        pub calls: Vec<String>,
        pub playing: bool,
    }

    impl MockAudioSink {
        fn record(&mut self, call: String) {
            self.calls.push(call);
        }
    }

    impl AudioSink for MockAudioSink {
        fn play(
            &mut self,
            _track: &AudioTrack,
            start_offset_secs: f32,
            volume: f32,
            loop_play: bool,
        ) -> Result<(), VideoError> {
            self.record(format!(
                "play@{start_offset_secs:.2} vol={volume:.2} loop={loop_play}"
            ));
            self.playing = true;
            Ok(())
        }
        fn pause(&mut self) {
            self.record("pause".to_string());
            self.playing = false;
        }
        fn resume(&mut self) {
            self.record("resume".to_string());
            self.playing = true;
        }
        fn stop(&mut self) {
            self.record("stop".to_string());
            self.playing = false;
        }
        fn set_volume(&mut self, volume: f32) {
            self.record(format!("volume={volume:.2}"));
        }
        fn is_playing(&self) -> bool {
            self.playing
        }
    }

    fn track() -> AudioTrack {
        // 2 seconds of mono 48 kHz tone-shaped PCM (values don't matter
        // for sync tests, only length + non-silence).
        AudioTrack::new(48_000, vec![0.5; 96_000])
    }

    fn player() -> VideoPlayer {
        VideoPlayer::new(
            VideoAsset::new("intro", "cutscenes/intro.mp4")
                .unwrap()
                .with_duration(10.0),
        )
    }

    #[test]
    fn audio_track_duration_peak_and_range_are_correct() {
        let track = AudioTrack::new(1_000, vec![0.0, -0.5, 0.25, 0.0]);
        assert!((track.duration_secs() - 0.004).abs() < 1e-6);
        assert!((track.peak() - 0.5).abs() < 1e-6);
        assert!(!track.is_silent(0.1));
        assert!(track.is_silent(0.6));
        assert_eq!(track.samples_in_range(0.001, 0.003), &[ -0.5, 0.25 ]);
        assert!(track.samples_in_range(9.0, 10.0).is_empty());
        assert!(AudioTrack::new(0, vec![1.0]).duration_secs() == 0.0);
    }

    #[test]
    fn sync_starts_audio_at_playhead_and_pauses_resumes_stops() {
        let mut sync = VideoAudioSync::new(MockAudioSink::default());
        sync.attach_track(track());
        let mut player = player();
        // Stopped player: no audio.
        sync.sync(&player).unwrap();
        assert!(sync.sink.calls.is_empty());

        player.play();
        player.step(1.0);
        sync.sync(&player).unwrap();
        assert_eq!(sync.sink.calls, vec!["play@1.00 vol=1.00 loop=false"]);
        assert!(sync.is_playing());

        // Small drift: no re-trigger, no volume call.
        player.step(0.1);
        sync.sync(&player).unwrap();
        assert_eq!(sync.sink.calls.len(), 1);

        player.pause();
        sync.sync(&player).unwrap();
        assert_eq!(sync.sink.calls[1], "pause");
        assert!(sync.is_paused());

        player.play();
        sync.sync(&player).unwrap();
        assert_eq!(sync.sink.calls[2], "resume");
        assert!(sync.is_playing());

        player.stop();
        sync.sync(&player).unwrap();
        assert_eq!(sync.sink.calls[3], "stop");
        assert!(!sync.is_playing());
    }

    #[test]
    fn sync_repositions_audio_on_seek_and_loop_wrap() {
        let mut sync = VideoAudioSync::new(MockAudioSink::default());
        sync.attach_track(track());
        let mut player = player();
        player.play();
        sync.sync(&player).unwrap();
        assert_eq!(sync.sink.calls.len(), 1);

        // Seek jump while playing restarts audio at the new head.
        player.seek(5.0);
        player.play();
        sync.sync(&player).unwrap();
        assert_eq!(sync.sink.calls[1], "play@5.00 vol=1.00 loop=false");

        // Volume change while playing adjusts the sink, no restart.
        player.set_volume(0.5);
        sync.sync(&player).unwrap();
        assert_eq!(sync.sink.calls[2], "volume=0.50");

        // Finish stops audio.
        player.seek(10.0);
        sync.sync(&player).unwrap();
        assert_eq!(player.state, PlaybackState::Finished);
        assert_eq!(sync.sink.calls[3], "stop");
    }

    #[test]
    fn sync_without_a_track_is_silent_and_never_calls_the_sink() {
        let mut sync = VideoAudioSync::new(MockAudioSink::default());
        let mut player = player();
        player.play();
        player.step(1.0);
        sync.sync(&player).unwrap();
        assert!(sync.sink.calls.is_empty());
        assert!(!sync.is_playing());
    }

    #[test]
    fn sync_looping_player_restarts_audio_at_wrap() {
        let mut sync = VideoAudioSync::new(MockAudioSink::default());
        sync.attach_track(track());
        let mut player = VideoPlayer::new(
            VideoAsset::new("loop", "cutscenes/loop.mp4")
                .unwrap()
                .with_duration(2.0)
                .with_loop(true),
        );
        player.play();
        player.step(0.5);
        sync.sync(&player).unwrap();
        assert_eq!(sync.sink.calls, vec!["play@0.50 vol=1.00 loop=true"]);
        // Wrap: 0.5 + 1.7 = 2.2s on a 2s loop lands at 0.2 — a 0.3s jump
        // back, which the sync treats as a seek and restarts audio at.
        // (The Kira sink also loops the track by itself via a loop region;
        // the restart keeps the two clocks aligned after the wrap.)
        player.step(1.7);
        sync.sync(&player).unwrap();
        assert_eq!(sync.sink.calls[1], "play@0.20 vol=1.00 loop=true");
    }

    #[test]
    fn sync_restarts_audio_when_loop_setting_changes() {
        let mut sync = VideoAudioSync::new(MockAudioSink::default());
        sync.attach_track(track());
        let mut player = player();
        player.play();
        sync.sync(&player).unwrap();
        assert_eq!(sync.sink.calls[0], "play@0.00 vol=1.00 loop=false");

        player.asset.loop_video = true;
        sync.sync(&player).unwrap();
        assert_eq!(sync.sink.calls[1], "play@0.00 vol=1.00 loop=true");

        player.asset.loop_video = false;
        sync.sync(&player).unwrap();
        assert_eq!(sync.sink.calls[2], "play@0.00 vol=1.00 loop=false");
    }

    #[test]
    fn sync_repositions_audio_after_seek_while_paused() {
        let mut sync = VideoAudioSync::new(MockAudioSink::default());
        sync.attach_track(track());
        let mut player = player();
        player.play();
        sync.sync(&player).unwrap();
        player.step(1.0);
        sync.sync(&player).unwrap();

        player.pause();
        sync.sync(&player).unwrap();
        player.seek(5.0);
        assert_eq!(player.state, PlaybackState::Paused);
        sync.sync(&player).unwrap();
        player.play();
        sync.sync(&player).unwrap();

        assert_eq!(
            sync.sink.calls[3], "play@5.00 vol=1.00 loop=false",
            "resuming after a paused seek must restart audio at the new playhead"
        );
    }

    #[test]
    fn sync_applies_volume_change_made_while_paused_before_resume() {
        let mut sync = VideoAudioSync::new(MockAudioSink::default());
        sync.attach_track(track());
        let mut player = player();
        player.play();
        sync.sync(&player).unwrap();

        player.pause();
        sync.sync(&player).unwrap();
        player.set_volume(0.25);
        sync.sync(&player).unwrap();
        player.play();
        sync.sync(&player).unwrap();

        assert_eq!(sync.sink.calls[2], "volume=0.25");
        assert_eq!(sync.sink.calls[3], "resume");
    }
}
