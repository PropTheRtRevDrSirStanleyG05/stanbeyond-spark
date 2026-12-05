//! Optional native decoder backed by system-installed `ffmpeg` and `ffprobe`.
//!
//! The tools are invoked as subprocesses and are not bundled with the engine.

use super::{
    audio::{AudioTrack, VideoAudioSource},
    VideoDecoder, VideoError, VideoFrame,
};
use serde_json::Value;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const MAX_DECODED_FRAME_BYTES: usize = 256 * 1024 * 1024;
/// Cap on extracted audio PCM: 256 MiB of mono f32 ≈ 22 minutes at 48 kHz.
/// Longer tracks are rejected rather than buffered unboundedly.
const MAX_AUDIO_PCM_BYTES: usize = 256 * 1024 * 1024;
/// Audio extraction sample rate (mono f32le). Fixed so the sync layer and
/// the Kira sink never need to resample.
pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
const FRAME_TIMESTAMP_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_DIAGNOSTIC_LINES: usize = 32;
const MAX_DIAGNOSTIC_CHARS: usize = 8 * 1024;

type DiagnosticLog = Arc<Mutex<VecDeque<String>>>;

/// A real native decoder that uses `ffprobe` to inspect a file and
/// `ffmpeg` to stream decoded RGBA frames. Neither executable is bundled.
///
/// The default executable names are resolved through `PATH`. Use
/// [`FfmpegCliDecoder::with_binaries`] to provide explicit executable paths.
/// Seeking is fast: the decode process is restarted with ffmpeg's input
/// `-ss` (keyframe seek) plus `-copyts` (absolute presentation timestamps
/// are preserved), then at most a short forward scan to the first frame at
/// or after the target — instead of re-decoding from the start of the file.
pub struct FfmpegCliDecoder {
    ffmpeg: PathBuf,
    ffprobe: PathBuf,
    path: Option<PathBuf>,
    width: u32,
    height: u32,
    duration_secs: f32,
    frame_bytes: usize,
    /// Input-seek offset for the running ffmpeg process (0 = from start).
    start_offset_secs: f32,
    /// Whether the open file has an audio stream (set by [`Self::probe`]).
    has_audio_stream: bool,
    child: Option<Child>,
    stdout: Option<ChildStdout>,
    timestamps: Option<Receiver<f32>>,
    stderr_reader: Option<JoinHandle<()>>,
    diagnostics: DiagnosticLog,
    pending_frame: Option<VideoFrame>,
}

impl Default for FfmpegCliDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl FfmpegCliDecoder {
    /// Use `ffmpeg` and `ffprobe` found through the current process `PATH`.
    pub fn new() -> Self {
        Self::with_binaries("ffmpeg", "ffprobe")
    }

    /// Use explicit executable paths. This is useful when a host application
    /// manages its own compatible FFmpeg installation.
    pub fn with_binaries(ffmpeg: impl Into<PathBuf>, ffprobe: impl Into<PathBuf>) -> Self {
        Self {
            ffmpeg: ffmpeg.into(),
            ffprobe: ffprobe.into(),
            path: None,
            width: 0,
            height: 0,
            duration_secs: 0.0,
            frame_bytes: 0,
            start_offset_secs: 0.0,
            has_audio_stream: false,
            child: None,
            stdout: None,
            timestamps: None,
            stderr_reader: None,
            diagnostics: Arc::new(Mutex::new(VecDeque::new())),
            pending_frame: None,
        }
    }

    /// Return whether both required executables can be run successfully.
    pub fn is_available() -> bool {
        command_version_succeeds(Path::new("ffmpeg"))
            && command_version_succeeds(Path::new("ffprobe"))
    }

    fn probe(&self, path: &Path) -> Result<(u32, u32, f32, usize, bool), VideoError> {
        let output = Command::new(&self.ffprobe)
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_type,width,height,duration:format=duration",
                "-of",
                "json",
            ])
            .arg(path)
            .output()
            .map_err(|error| command_spawn_error(&self.ffprobe, error))?;
        if !output.status.success() {
            let detail = String::from_utf8_lossy(&output.stderr);
            return Err(VideoError::Decoder(format!(
                "ffprobe could not inspect '{}': {}",
                path.display(),
                detail.trim()
            )));
        }

        let metadata: Value = serde_json::from_slice(&output.stdout)
            .map_err(|error| VideoError::Decoder(format!("invalid ffprobe JSON: {error}")))?;
        let streams = metadata
            .get("streams")
            .and_then(Value::as_array)
            .ok_or_else(|| VideoError::Decoder("video file has no streams".to_string()))?;
        let stream = streams
            .iter()
            .find(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("video"))
            .ok_or_else(|| VideoError::Decoder("video file has no video stream".to_string()))?;
        let has_audio = streams
            .iter()
            .any(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("audio"));
        let width = stream
            .get("width")
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .filter(|value| *value > 0)
            .ok_or_else(|| VideoError::Decoder("video stream has invalid width".to_string()))?;
        let height = stream
            .get("height")
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .filter(|value| *value > 0)
            .ok_or_else(|| VideoError::Decoder("video stream has invalid height".to_string()))?;
        let frame_bytes = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .filter(|bytes| *bytes <= MAX_DECODED_FRAME_BYTES)
            .ok_or_else(|| {
                VideoError::Decoder(format!(
                    "decoded frame is too large (limit: {MAX_DECODED_FRAME_BYTES} RGBA bytes)"
                ))
            })?;
        let duration_secs = stream
            .get("duration")
            .and_then(value_as_nonnegative_finite_f32)
            .or_else(|| {
                metadata
                    .get("format")
                    .and_then(|format| format.get("duration"))
                    .and_then(value_as_nonnegative_finite_f32)
            })
            .unwrap_or(0.0);

        Ok((width, height, duration_secs, frame_bytes, has_audio))
    }

    fn spawn_decoder(&mut self) -> Result<(), VideoError> {
        let path = self
            .path
            .as_ref()
            .ok_or_else(|| VideoError::Decoder("decoder has no open file".to_string()))?;
        // Fast input seek: `-ss` before `-i` seeks to the nearest keyframe
        // instead of decoding from 0, and `-copyts` keeps the absolute
        // presentation timestamps the session syncs on (without it ffmpeg
        // resets the first frame's pts to 0 — verified against system
        // ffmpeg: `-ss 4.2` alone yields pts_time 0, with `-copyts` 4.2).
        let start_offset = if self.start_offset_secs > 0.0 {
            format!("{}", self.start_offset_secs)
        } else {
            String::new()
        };
        let mut command = Command::new(&self.ffmpeg);
        command
            .arg("-hide_banner")
            .arg("-nostdin")
            .arg("-nostats")
            .arg("-loglevel")
            .arg("info");
        if !start_offset.is_empty() {
            command.arg("-ss").arg(&start_offset).arg("-copyts");
        }
        let mut child = command
            .arg("-i")
            .arg(path)
            .args([
                "-map",
                "0:v:0",
                "-vf",
                "format=rgba,showinfo",
                "-fps_mode",
                "passthrough",
                "-an",
                "-sn",
                "-dn",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgba",
                "pipe:1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| command_spawn_error(&self.ffmpeg, error))?;

        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(VideoError::Decoder(
                "ffmpeg did not provide a frame output stream".to_string(),
            ));
        };
        let Some(stderr) = child.stderr.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(VideoError::Decoder(
                "ffmpeg did not provide a diagnostic stream".to_string(),
            ));
        };

        let (timestamp_tx, timestamp_rx) = mpsc::channel();
        let diagnostics = Arc::new(Mutex::new(VecDeque::new()));
        let thread_diagnostics = Arc::clone(&diagnostics);
        let stderr_reader = match thread::Builder::new()
            .name("video-ffmpeg-stderr".to_string())
            .spawn(move || {
                for line in BufReader::new(stderr).lines() {
                    let Ok(line) = line else { break };
                    if let Some(timestamp) = parse_pts_time(&line) {
                        if timestamp_tx.send(timestamp).is_err() {
                            break;
                        }
                    } else {
                        push_diagnostic(&thread_diagnostics, line);
                    }
                }
            }) {
            Ok(reader) => reader,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(VideoError::Decoder(format!(
                    "could not start ffmpeg diagnostic reader: {error}"
                )));
            }
        };

        self.child = Some(child);
        self.stdout = Some(stdout);
        self.timestamps = Some(timestamp_rx);
        self.stderr_reader = Some(stderr_reader);
        self.diagnostics = diagnostics;
        Ok(())
    }

    fn read_frame(&mut self) -> Result<Option<VideoFrame>, VideoError> {
        if self.path.is_none() {
            return Err(VideoError::Decoder(
                "ffmpeg decoder is not open".to_string(),
            ));
        }
        if self.stdout.is_none() {
            return Ok(None);
        }

        let mut rgba = Vec::new();
        rgba.try_reserve_exact(self.frame_bytes).map_err(|error| {
            VideoError::Decoder(format!("could not allocate decoded RGBA frame: {error}"))
        })?;
        rgba.resize(self.frame_bytes, 0);

        let first_byte = match self
            .stdout
            .as_mut()
            .expect("stdout checked above")
            .read(&mut rgba[..1])
        {
            Ok(count) => count,
            Err(error) => {
                let detail = self.diagnostic_text();
                self.stop_process();
                return Err(VideoError::Decoder(format!(
                    "could not read decoded frame: {error}{detail}"
                )));
            }
        };
        if first_byte == 0 {
            return self.finish_decode();
        }
        if let Err(error) = self
            .stdout
            .as_mut()
            .expect("stdout remains open until EOF")
            .read_exact(&mut rgba[1..])
        {
            let detail = self.diagnostic_text();
            self.stop_process();
            return Err(VideoError::Decoder(format!(
                "ffmpeg returned an incomplete RGBA frame: {error}{detail}"
            )));
        }

        let timestamp = match self
            .timestamps
            .as_ref()
            .expect("timestamp receiver is created with ffmpeg")
            .recv_timeout(FRAME_TIMESTAMP_TIMEOUT)
        {
            Ok(timestamp) => timestamp,
            Err(RecvTimeoutError::Timeout) => {
                let detail = self.diagnostic_text();
                self.stop_process();
                return Err(VideoError::Decoder(format!(
                    "ffmpeg did not report a timestamp for a decoded frame{detail}"
                )));
            }
            Err(RecvTimeoutError::Disconnected) => {
                let detail = self.diagnostic_text();
                self.stop_process();
                return Err(VideoError::Decoder(format!(
                    "ffmpeg ended before reporting a frame timestamp{detail}"
                )));
            }
        };

        Ok(Some(VideoFrame {
            rgba,
            width: self.width,
            height: self.height,
            timestamp_secs: timestamp,
        }))
    }

    fn finish_decode(&mut self) -> Result<Option<VideoFrame>, VideoError> {
        self.stdout.take();
        self.timestamps.take();
        let status = self
            .child
            .take()
            .map(|mut child| child.wait())
            .transpose()
            .map_err(|error| VideoError::Decoder(format!("could not wait for ffmpeg: {error}")))?;
        self.join_stderr_reader();

        match status {
            Some(status) if status.success() => Ok(None),
            Some(status) => Err(VideoError::Decoder(format!(
                "ffmpeg exited with {}{}",
                exit_status_description(status),
                self.diagnostic_text()
            ))),
            None => Ok(None),
        }
    }

    fn stop_process(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.stdout.take();
        self.timestamps.take();
        self.join_stderr_reader();
    }

    fn join_stderr_reader(&mut self) {
        if let Some(reader) = self.stderr_reader.take() {
            let _ = reader.join();
        }
    }

    fn diagnostic_text(&self) -> String {
        let lines = self
            .diagnostics
            .lock()
            .map(|lines| lines.iter().cloned().collect::<Vec<_>>().join(" | "))
            .unwrap_or_else(|_| "diagnostic log unavailable".to_string());
        if lines.is_empty() {
            String::new()
        } else {
            format!(": {lines}")
        }
    }
}

impl VideoDecoder for FfmpegCliDecoder {
    fn open(&mut self, path: &str) -> Result<(), VideoError> {
        self.close();
        let path_buf = PathBuf::from(path);
        if !path_buf.exists() {
            return Err(VideoError::FileNotFound(path.to_string()));
        }
        let (width, height, duration_secs, frame_bytes, has_audio) =
            self.probe(&path_buf)?;
        self.path = Some(path_buf);
        self.width = width;
        self.height = height;
        self.duration_secs = duration_secs;
        self.frame_bytes = frame_bytes;
        self.has_audio_stream = has_audio;
        self.start_offset_secs = 0.0;
        if let Err(error) = self.spawn_decoder() {
            self.close();
            return Err(error);
        }
        Ok(())
    }

    fn next_frame(&mut self) -> Result<Option<VideoFrame>, VideoError> {
        if let Some(frame) = self.pending_frame.take() {
            return Ok(Some(frame));
        }
        self.read_frame()
    }

    fn seek(&mut self, timestamp_secs: f32) -> Result<(), VideoError> {
        if !timestamp_secs.is_finite() {
            return Err(VideoError::Decoder(
                "seek timestamp must be finite".to_string(),
            ));
        }
        if self.path.is_none() {
            return Err(VideoError::Decoder(
                "ffmpeg decoder is not open".to_string(),
            ));
        }

        self.pending_frame = None;
        self.stop_process();
        // Input seek: ffmpeg jumps to the nearest keyframe at or before
        // the target, so the forward scan below only covers the
        // keyframe-to-target gap (frames, not the whole file).
        self.start_offset_secs = timestamp_secs.max(0.0);
        self.spawn_decoder()?;
        loop {
            match self.read_frame()? {
                Some(frame) if frame.timestamp_secs >= timestamp_secs => {
                    self.pending_frame = Some(frame);
                    return Ok(());
                }
                Some(_) => {}
                None => return Ok(()),
            }
        }
    }

    fn close(&mut self) {
        self.stop_process();
        self.path = None;
        self.pending_frame = None;
        self.start_offset_secs = 0.0;
        self.has_audio_stream = false;
    }

    fn duration_secs(&self) -> f32 {
        self.duration_secs
    }

    fn is_open(&self) -> bool {
        self.path.is_some()
    }
}

impl VideoAudioSource for FfmpegCliDecoder {
    fn extract_audio_track(&mut self) -> Result<Option<AudioTrack>, VideoError> {
        let Some(path) = self.path.clone() else {
            return Err(VideoError::Decoder(
                "ffmpeg decoder is not open".to_string(),
            ));
        };
        if !self.has_audio_stream {
            return Ok(None);
        }
        // Whole-track decode to mono f32 PCM at a fixed rate. This runs
        // ffmpeg to completion, so hosts should call it once (e.g. at
        // preview open) and cache the track — never per frame.
        let output = Command::new(&self.ffmpeg)
            .args([
                "-hide_banner",
                "-nostdin",
                "-v",
                "error",
                "-i",
            ])
            .arg(&path)
            .args([
                "-map",
                "0:a:0",
                "-ac",
                "1",
                "-ar",
                AUDIO_SAMPLE_RATE.to_string().as_str(),
                "-f",
                "f32le",
                "-",
            ])
            .output()
            .map_err(|error| command_spawn_error(&self.ffmpeg, error))?;
        if !output.status.success() {
            return Err(VideoError::Decoder(format!(
                "ffmpeg could not decode audio from '{}': {}",
                path.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        if output.stdout.len() > MAX_AUDIO_PCM_BYTES {
            return Err(VideoError::Decoder(format!(
                "audio track exceeds the {MAX_AUDIO_PCM_BYTES}-byte PCM cap"
            )));
        }
        if output.stdout.len() % 4 != 0 {
            return Err(VideoError::Decoder(
                "ffmpeg returned a truncated audio sample".to_string(),
            ));
        }
        let samples = output
            .stdout
            .chunks_exact(4)
            .map(|chunk| {
                let value = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                if value.is_finite() {
                    value.clamp(-1.0, 1.0)
                } else {
                    0.0
                }
            })
            .collect::<Vec<_>>();
        Ok(Some(AudioTrack::new(AUDIO_SAMPLE_RATE, samples)))
    }

    fn has_audio(&self) -> bool {
        self.has_audio_stream
    }
}

impl Drop for FfmpegCliDecoder {
    fn drop(&mut self) {
        self.stop_process();
    }
}

fn command_version_succeeds(executable: &Path) -> bool {
    Command::new(executable)
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn command_spawn_error(executable: &Path, error: std::io::Error) -> VideoError {
    if error.kind() == std::io::ErrorKind::NotFound {
        VideoError::DecoderUnavailable
    } else {
        VideoError::Decoder(format!("could not run '{}': {error}", executable.display()))
    }
}

fn value_as_nonnegative_finite_f32(value: &Value) -> Option<f32> {
    let number = value
        .as_f64()
        .or_else(|| value.as_str()?.parse::<f64>().ok())?;
    let number = number as f32;
    (number.is_finite() && number >= 0.0).then_some(number)
}

fn parse_pts_time(line: &str) -> Option<f32> {
    let value = line
        .split_once("pts_time:")?
        .1
        .split_ascii_whitespace()
        .next()?;
    let timestamp = value.parse::<f32>().ok()?;
    timestamp.is_finite().then_some(timestamp)
}

fn push_diagnostic(log: &DiagnosticLog, line: String) {
    let line = line.chars().take(1024).collect::<String>();
    let Ok(mut lines) = log.lock() else { return };
    lines.push_back(line);
    while lines.len() > MAX_DIAGNOSTIC_LINES
        || lines.iter().map(String::len).sum::<usize>() > MAX_DIAGNOSTIC_CHARS
    {
        lines.pop_front();
    }
}

fn exit_status_description(status: ExitStatus) -> String {
    status
        .code()
        .map(|code| format!("exit code {code}"))
        .unwrap_or_else(|| "a signal".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let count = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "stanbeyond-video-{}-{nonce}-{count}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn parses_showinfo_timestamps_without_accepting_non_finite_values() {
        assert_eq!(
            parse_pts_time("[Parsed_showinfo] n: 1 pts: 8192 pts_time:0.5 duration: 8192"),
            Some(0.5)
        );
        assert_eq!(parse_pts_time("[showinfo] pts_time:N/A"), None);
        assert_eq!(parse_pts_time("[showinfo] pts_time:NaN"), None);
        assert_eq!(parse_pts_time("no timestamp here"), None);
    }

    #[test]
    fn decodes_real_video_file_to_rgba_and_seeks_by_presentation_timestamp() {
        if !FfmpegCliDecoder::is_available() {
            eprintln!("skipping real decoder test: ffmpeg and ffprobe are not both available");
            return;
        }

        let temp = TempDir::new();
        let clip = temp.0.join("tiny.mp4");
        let output = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=16x16:r=2:d=1",
                "-frames:v",
                "2",
                "-c:v",
                "mpeg4",
                "-y",
            ])
            .arg(&clip)
            .output()
            .expect("ffmpeg is available");
        assert!(
            output.status.success(),
            "could not create test video: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let mut decoder = FfmpegCliDecoder::new();
        decoder.open(clip.to_str().unwrap()).unwrap();
        assert!(decoder.is_open());
        assert!((decoder.duration_secs() - 1.0).abs() < 0.01);

        let first = decoder.next_frame().unwrap().unwrap();
        assert_eq!((first.width, first.height), (16, 16));
        assert!(first.is_well_formed());
        assert!(first.timestamp_secs.abs() < 0.01);
        assert!(
            first.rgba[0] > 200,
            "expected red pixel, got {:?}",
            &first.rgba[..4]
        );
        assert!(first.rgba[1] < 20 && first.rgba[2] < 20);
        assert_eq!(first.rgba[3], 255);

        let second = decoder.next_frame().unwrap().unwrap();
        assert!((second.timestamp_secs - 0.5).abs() < 0.01);
        assert!(decoder.next_frame().unwrap().is_none());

        decoder.seek(0.4).unwrap();
        let after_seek = decoder.next_frame().unwrap().unwrap();
        assert!((after_seek.timestamp_secs - 0.5).abs() < 0.01);
        decoder.close();
        assert!(!decoder.is_open());
    }

    #[test]
    fn missing_video_file_returns_file_not_found() {
        let temp = TempDir::new();
        let missing = temp.0.join("missing.mp4");
        let mut decoder = FfmpegCliDecoder::new();
        assert!(matches!(
            decoder.open(missing.to_str().unwrap()),
            Err(VideoError::FileNotFound(_))
        ));
    }

    fn make_clip_with_tone(dir: &Path, name: &str, seconds: u32) -> PathBuf {
        let clip = dir.join(name);
        let output = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                format!("color=c=red:s=64x64:r=10:d={seconds}").as_str(),
                "-f",
                "lavfi",
                "-i",
                format!("sine=frequency=440:d={seconds}").as_str(),
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
                "-y",
            ])
            .arg(&clip)
            .output()
            .expect("ffmpeg is available");
        assert!(
            output.status.success(),
            "could not create test video with audio: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        clip
    }

    #[test]
    fn extracts_mono_audio_track_from_generated_mp4_with_tone() {
        if !FfmpegCliDecoder::is_available() {
            eprintln!("skipping audio test: ffmpeg and ffprobe are not both available");
            return;
        }
        let temp = TempDir::new();
        let clip = make_clip_with_tone(&temp.0, "tone.mp4", 2);
        let mut decoder = FfmpegCliDecoder::new();
        decoder.open(clip.to_str().unwrap()).unwrap();
        assert!(decoder.has_audio(), "generated clip has an audio stream");
        let track = decoder
            .extract_audio_track()
            .unwrap()
            .expect("audio track present");
        assert_eq!(track.sample_rate, AUDIO_SAMPLE_RATE);
        assert!(
            (track.duration_secs() - 2.0).abs() < 0.15,
            "audio duration ~2s, got {}",
            track.duration_secs()
        );
        assert!(
            track.peak() > 0.1,
            "sine tone must not be silent (peak {})",
            track.peak()
        );
        assert!(!track.is_silent(0.01));
        decoder.close();
    }

    #[test]
    fn video_without_audio_reports_no_audio_track() {
        if !FfmpegCliDecoder::is_available() {
            eprintln!("skipping audio test: ffmpeg and ffprobe are not both available");
            return;
        }
        let temp = TempDir::new();
        let clip = temp.0.join("silent.mp4");
        let output = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=16x16:r=2:d=1",
                "-frames:v",
                "2",
                "-c:v",
                "mpeg4",
                "-y",
            ])
            .arg(&clip)
            .output()
            .expect("ffmpeg is available");
        assert!(output.status.success());
        let mut decoder = FfmpegCliDecoder::new();
        decoder.open(clip.to_str().unwrap()).unwrap();
        assert!(!decoder.has_audio());
        assert!(decoder.extract_audio_track().unwrap().is_none());
        decoder.close();
    }

    #[test]
    fn seek_uses_input_seek_and_lands_fast_on_a_long_clip() {
        if !FfmpegCliDecoder::is_available() {
            eprintln!("skipping seek test: ffmpeg and ffprobe are not both available");
            return;
        }
        let temp = TempDir::new();
        // 30 s at 10 fps: a from-zero rescan would decode ~300 frames;
        // input seek jumps to the keyframe near the target instead.
        let clip = temp.0.join("long.mp4");
        let output = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=green:s=64x64:r=10:d=30",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-g",
                "30",
                "-y",
            ])
            .arg(&clip)
            .output()
            .expect("ffmpeg is available");
        assert!(
            output.status.success(),
            "could not create long test video: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut decoder = FfmpegCliDecoder::new();
        decoder.open(clip.to_str().unwrap()).unwrap();
        assert!((decoder.duration_secs() - 30.0).abs() < 0.5);

        // Warm the process once (first spawn pays process-start cost).
        decoder.seek(1.0).unwrap();
        let _ = decoder.next_frame().unwrap();

        let start = std::time::Instant::now();
        decoder.seek(25.0).unwrap();
        let frame = decoder.next_frame().unwrap().expect("frame at 25s");
        let elapsed = start.elapsed();
        assert!(
            frame.timestamp_secs >= 25.0 && frame.timestamp_secs < 26.0,
            "seek must land on the first frame >= 25s, got {}",
            frame.timestamp_secs
        );
        // Generous bound for a loaded CI/VM box: input seek + a short
        // forward scan is far below a full 25-second rescan.
        assert!(
            elapsed.as_secs_f32() < 5.0,
            "seek to 25s took {elapsed:?} — expected an input seek, not a rescan"
        );
        decoder.close();
    }
}
