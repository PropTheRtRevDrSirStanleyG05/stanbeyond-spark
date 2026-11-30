//! Optional native decoder backed by system-installed `ffmpeg` and `ffprobe`.
//!
//! The tools are invoked as subprocesses and are not bundled with the engine.

use super::{VideoDecoder, VideoError, VideoFrame};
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
const FRAME_TIMESTAMP_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_DIAGNOSTIC_LINES: usize = 32;
const MAX_DIAGNOSTIC_CHARS: usize = 8 * 1024;

type DiagnosticLog = Arc<Mutex<VecDeque<String>>>;

/// A real native decoder that uses `ffprobe` to inspect a file and
/// `ffmpeg` to stream decoded RGBA frames. Neither executable is bundled.
///
/// The default executable names are resolved through `PATH`. Use
/// [`FfmpegCliDecoder::with_binaries`] to provide explicit executable paths.
/// Seeking is correct but currently decodes forward from the start of the
/// file, so it may be slow for long videos.
pub struct FfmpegCliDecoder {
    ffmpeg: PathBuf,
    ffprobe: PathBuf,
    path: Option<PathBuf>,
    width: u32,
    height: u32,
    duration_secs: f32,
    frame_bytes: usize,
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

    fn probe(&self, path: &Path) -> Result<(u32, u32, f32, usize), VideoError> {
        let output = Command::new(&self.ffprobe)
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=width,height,duration:format=duration",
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
        let stream = metadata
            .get("streams")
            .and_then(Value::as_array)
            .and_then(|streams| streams.first())
            .ok_or_else(|| VideoError::Decoder("video file has no video stream".to_string()))?;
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
        let duration_secs = metadata
            .get("streams")
            .and_then(Value::as_array)
            .and_then(|streams| streams.first())
            .and_then(|stream| stream.get("duration"))
            .and_then(value_as_nonnegative_finite_f32)
            .or_else(|| {
                metadata
                    .get("format")
                    .and_then(|format| format.get("duration"))
                    .and_then(value_as_nonnegative_finite_f32)
            })
            .unwrap_or(0.0);

        Ok((width, height, duration_secs, frame_bytes))
    }

    fn spawn_decoder(&mut self) -> Result<(), VideoError> {
        let path = self
            .path
            .as_ref()
            .ok_or_else(|| VideoError::Decoder("decoder has no open file".to_string()))?;
        let mut child = Command::new(&self.ffmpeg)
            .args([
                "-hide_banner",
                "-nostdin",
                "-nostats",
                "-loglevel",
                "info",
                "-i",
            ])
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
        let (width, height, duration_secs, frame_bytes) = self.probe(&path_buf)?;
        self.path = Some(path_buf);
        self.width = width;
        self.height = height;
        self.duration_secs = duration_secs;
        self.frame_bytes = frame_bytes;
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
    }

    fn duration_secs(&self) -> f32 {
        self.duration_secs
    }

    fn is_open(&self) -> bool {
        self.path.is_some()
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
}
