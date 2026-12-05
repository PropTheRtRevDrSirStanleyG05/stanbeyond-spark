//! Background video decoding (V11).
//!
//! [`VideoPlaybackSession`](super::VideoPlaybackSession) decodes on the
//! calling thread: a slow frame or a seek rescan blocks the editor. This
//! module moves the decoder onto a worker thread and gives the host a
//! session with the same transport API whose [`AsyncPlaybackSession::step`]
//! never blocks: it only drains frames the worker has already decoded.
//!
//! Design:
//!
//! * One worker thread owns a `Box<dyn VideoDecoder + Send>`. It reads
//!   commands (`Open` / `Seek` / `Shutdown`) and sends back events
//!   (`Opened` / `Frame` / `End` / `Error`) over a bounded channel
//!   (capacity 8), so a host that stops consuming applies backpressure
//!   instead of growing memory without bound.
//! * Every frame carries the generation it was decoded under. A seek or
//!   re-open bumps the generation (the worker reports the new generation
//!   in its `Opened` event; seeks are bumped on both sides, one per
//!   command); frames from older generations are dropped on receipt, so
//!   a seek can never display a stale frame.
//! * The worker's frame send retries with a short timeout and checks for
//!   commands between retries, so a seek issued while the channel is
//!   full is still honoured promptly instead of waiting for the host to
//!   drain eight frames.
//! * Frame selection by presentation timestamp is identical to the
//!   synchronous session: the latest buffered frame at or before the
//!   playhead is displayed.

use super::{VideoDecoder, VideoError, VideoFrame, VideoPlayer};
use std::collections::VecDeque;
use std::sync::mpsc::{
    sync_channel, Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError,
};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// Frames the worker may hold before the host drains them. Small on
/// purpose: decoded RGBA is large, and backpressure is the point.
const WORKER_CHANNEL_CAPACITY: usize = 8;
/// How long [`AsyncPlaybackSession::open`] waits for the worker to open
/// the file (process spawn + ffprobe) before giving up.
const OPEN_TIMEOUT: Duration = Duration::from_secs(30);
/// Send retry slice: while the channel is full, the worker sleeps this
/// long between retries (and re-checks for seek/shutdown commands).
const SEND_RETRY: Duration = Duration::from_millis(1);
/// Seek pre-roll: the worker seeks the decoder this far *before* the
/// requested playhead, so it also delivers the last frame at or before
/// the playhead (the frame the session must display right after a seek).
/// Without it, a seek could only ever show the first frame *after* the
/// playhead, and only once the playhead advanced past it. 0.5 s of
/// extra decode per seek is the cost; the sync session pays the same
/// idea by rescanning from 0.
const SEEK_PRE_ROLL_SECS: f32 = 0.5;

enum WorkerCommand {
    Open { path: String },
    Seek { timestamp_secs: f32 },
    Shutdown,
}

enum WorkerEvent {
    Opened { generation: u64, duration_secs: f32 },
    OpenFailed { message: String },
    Frame { generation: u64, frame: VideoFrame },
    /// End of stream for this generation (no more frames coming unless
    /// a later seek restarts decoding).
    End { generation: u64 },
    Error { generation: u64, message: String },
}

/// Outcome of sending one worker event while the channel may be full.
enum SendOutcome {
    /// The event was delivered.
    Sent,
    /// The host is gone, or asked for shutdown: exit the worker.
    Shutdown,
    /// A seek arrived while the send was blocked. The pending event is
    /// dropped (its frame is stale by definition) and the worker must
    /// apply this seek next.
    Seeked(f32),
}

/// Send one event, retrying while the channel is full (stable
/// `try_send` + a short sleep; `SyncSender::send_timeout` is unstable).
/// A seek that arrives while blocked is reported back so the worker can
/// apply it immediately instead of losing it.
fn try_send(
    events: &SyncSender<WorkerEvent>,
    commands: &Receiver<WorkerCommand>,
    event: WorkerEvent,
) -> SendOutcome {
    let mut event = Some(event);
    loop {
        let Some(current) = event.take() else {
            return SendOutcome::Sent;
        };
        match events.try_send(current) {
            Ok(()) => return SendOutcome::Sent,
            Err(std::sync::mpsc::TrySendError::Full(ev)) => {
                match commands.try_recv() {
                    Ok(WorkerCommand::Shutdown) => return SendOutcome::Shutdown,
                    Ok(WorkerCommand::Seek { timestamp_secs }) => {
                        return SendOutcome::Seeked(timestamp_secs);
                    }
                    // A re-open while blocked: keep retrying the send;
                    // the open command is handled by the main loop next.
                    Ok(WorkerCommand::Open { .. }) | Err(_) => {
                        event = Some(ev);
                        std::thread::sleep(SEND_RETRY);
                    }
                }
            }
            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
                return SendOutcome::Shutdown;
            }
        }
    }
}

/// The worker thread: owns the decoder, decodes ahead, reports events.
///
/// Seeks that arrive while a frame send is blocked are not lost: they
/// land in `pending_seek` and are applied at the top of the loop (each
/// application bumps the generation, so frames decoded under the old
/// generation are dropped by the host).
fn worker_loop(
    mut decoder: Box<dyn VideoDecoder + Send>,
    commands: Receiver<WorkerCommand>,
    events: SyncSender<WorkerEvent>,
) {
    let mut generation: u64 = 0;
    let mut opened = false;
    let mut ended = false;
    let mut pending_seek: Option<f32> = None;

    // Send one event; on a seek seen while blocked, stash it in
    // `pending_seek` and report whether the worker should exit.
    macro_rules! send_event {
        ($event:expr) => {
            match try_send(&events, &commands, $event) {
                SendOutcome::Sent => {}
                SendOutcome::Shutdown => {
                    decoder.close();
                    return;
                }
                SendOutcome::Seeked(next) => {
                    pending_seek = Some(next);
                }
            }
        };
    }

    loop {
        // 1. Apply any seek that arrived while a send was blocked.
        while let Some(timestamp_secs) = pending_seek.take() {
            generation = generation.wrapping_add(1);
            ended = false;
            if let Err(error) = decoder.seek((timestamp_secs - SEEK_PRE_ROLL_SECS).max(0.0)) {
                ended = true;
                send_event!(WorkerEvent::Error {
                    generation,
                    message: error.to_string(),
                });
            }
        }

        // 2. Drain all pending commands without blocking.
        loop {
            match commands.try_recv() {
                Ok(WorkerCommand::Shutdown) => {
                    decoder.close();
                    return;
                }
                Ok(WorkerCommand::Open { path }) => {
                    generation = generation.wrapping_add(1);
                    ended = false;
                    match decoder.open(&path) {
                        Ok(()) => {
                            opened = true;
                            let duration = decoder.duration_secs();
                            send_event!(WorkerEvent::Opened {
                                generation,
                                duration_secs: duration,
                            });
                        }
                        Err(error) => {
                            opened = false;
                            send_event!(WorkerEvent::OpenFailed {
                                message: error.to_string(),
                            });
                        }
                    }
                }
                Ok(WorkerCommand::Seek { timestamp_secs }) => {
                    if opened {
                        pending_seek = Some(timestamp_secs);
                        break;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    decoder.close();
                    return;
                }
            }
        }
        // A command-drained seek is applied at the top of the loop.
        if pending_seek.is_some() {
            continue;
        }

        if !opened || ended {
            // Nothing to decode: park until a command arrives.
            match commands.recv() {
                Ok(WorkerCommand::Shutdown) => break,
                Ok(WorkerCommand::Open { path }) => {
                    generation = generation.wrapping_add(1);
                    ended = false;
                    match decoder.open(&path) {
                        Ok(()) => {
                            opened = true;
                            let duration = decoder.duration_secs();
                            send_event!(WorkerEvent::Opened {
                                generation,
                                duration_secs: duration,
                            });
                        }
                        Err(error) => {
                            opened = false;
                            send_event!(WorkerEvent::OpenFailed {
                                message: error.to_string(),
                            });
                        }
                    }
                }
                Ok(WorkerCommand::Seek { timestamp_secs }) => {
                    if opened {
                        pending_seek = Some(timestamp_secs);
                    }
                }
                Err(_) => break,
            }
            continue;
        }

        // 3. Decode one frame (this blocking read is the worker's job).
        match decoder.next_frame() {
            Ok(Some(frame)) => {
                if !frame.is_well_formed()
                    || frame.width == 0
                    || frame.height == 0
                    || !frame.timestamp_secs.is_finite()
                {
                    ended = true;
                    send_event!(WorkerEvent::Error {
                        generation,
                        message: "decoder returned a malformed frame".to_string(),
                    });
                    continue;
                }
                send_event!(WorkerEvent::Frame { generation, frame });
            }
            Ok(None) => {
                ended = true;
                send_event!(WorkerEvent::End { generation });
            }
            Err(error) => {
                ended = true;
                send_event!(WorkerEvent::Error {
                    generation,
                    message: error.to_string(),
                });
            }
        }
    }
    decoder.close();
}

/// Asynchronous counterpart to [`super::VideoPlaybackSession`]: same
/// transport API and PTS frame selection, but decoding happens on a
/// worker thread and [`AsyncPlaybackSession::step`] never blocks on I/O.
///
/// The worker thread is spawned by [`AsyncPlaybackSession::spawn`] and
/// joined by [`AsyncPlaybackSession::close`] / drop. `open` waits (up to
/// 30 s) for the worker to open the file and report its duration.
pub struct AsyncPlaybackSession {
    player: VideoPlayer,
    commands: Sender<WorkerCommand>,
    events: Receiver<WorkerEvent>,
    worker: Option<JoinHandle<()>>,
    buffer: VecDeque<VideoFrame>,
    latest_frame: Option<VideoFrame>,
    generation: u64,
    eos: bool,
    pending_error: Option<String>,
    frames_received: u64,
    frames_dropped_stale: u64,
    open: bool,
}

impl AsyncPlaybackSession {
    /// Spawn the decode worker for `player`'s asset. Nothing is opened
    /// yet — call [`AsyncPlaybackSession::open`] next.
    pub fn spawn(player: VideoPlayer, decoder: impl VideoDecoder + Send + 'static) -> Self {
        let (command_tx, command_rx) = std::sync::mpsc::channel();
        let (event_tx, event_rx) = sync_channel(WORKER_CHANNEL_CAPACITY);
        let worker = thread::Builder::new()
            .name("video-decode-worker".to_string())
            .spawn(move || worker_loop(Box::new(decoder), command_rx, event_tx))
            .ok();
        Self {
            player,
            commands: command_tx,
            events: event_rx,
            worker,
            buffer: VecDeque::new(),
            latest_frame: None,
            generation: 0,
            eos: false,
            pending_error: None,
            frames_received: 0,
            frames_dropped_stale: 0,
            open: false,
        }
    }

    /// Open the player's asset on the worker and wait for its duration.
    /// A second call re-opens (the worker closes the old file first).
    pub fn open(&mut self) -> Result<(), VideoError> {
        self.player.stop();
        self.latest_frame = None;
        self.buffer.clear();
        self.eos = false;
        self.pending_error = None;
        self.open = false;
        if self.worker.is_none() {
            return Err(VideoError::Decoder(
                "decode worker thread could not be spawned".to_string(),
            ));
        }
        let path = self.player.asset.path.clone();
        self.commands
            .send(WorkerCommand::Open { path })
            .map_err(|_| VideoError::Decoder("decode worker is gone".to_string()))?;
        loop {
            match self.events.recv_timeout(OPEN_TIMEOUT) {
                Ok(WorkerEvent::Opened {
                    generation,
                    duration_secs,
                }) => {
                    if !duration_secs.is_finite() || duration_secs < 0.0 {
                        return Err(VideoError::Decoder(
                            "decoder reported an invalid duration".to_string(),
                        ));
                    }
                    self.generation = generation;
                    self.player.duration_secs = duration_secs;
                    self.player.asset.duration_secs = duration_secs;
                    self.open = true;
                    // The worker is already decoding ahead; drain what is
                    // available without blocking and prime the first frame.
                    self.drain_events();
                    self.advance_due_frames();
                    return Ok(());
                }
                Ok(WorkerEvent::OpenFailed { message }) => {
                    return Err(VideoError::Decoder(message));
                }
                Ok(_) => {
                    // Frames cannot precede Opened on the channel; any
                    // other event here is a stale-generation artefact —
                    // keep waiting for the open verdict.
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(VideoError::Decoder(
                        "decode worker did not open the video in time".to_string(),
                    ));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(VideoError::Decoder("decode worker is gone".to_string()));
                }
            }
        }
    }

    pub fn play(&mut self) -> Result<(), VideoError> {
        let restart = self.player.state == super::PlaybackState::Finished;
        self.player.play();
        if restart && self.open {
            self.request_seek(0.0);
        }
        Ok(())
    }

    pub fn pause(&mut self) {
        self.player.pause();
    }

    pub fn stop(&mut self) -> Result<(), VideoError> {
        self.player.stop();
        if self.open {
            self.request_seek(0.0);
        } else {
            self.latest_frame = None;
            self.buffer.clear();
        }
        Ok(())
    }

    /// Seek to the clamped playhead. The worker restarts decoding at the
    /// new generation; buffered frames from the old generation are
    /// dropped. Never blocks on decode.
    pub fn seek(&mut self, timestamp_secs: f32) -> Result<(), VideoError> {
        self.player.seek(timestamp_secs);
        if self.open {
            self.request_seek(self.player.position_secs);
        }
        Ok(())
    }

    /// Advance playback by host time and promote every buffered frame due
    /// at the new playhead. Never blocks: only already-decoded frames are
    /// drained. Loop wrap restarts decode from the beginning.
    pub fn step(&mut self, dt: f32) -> Result<(), VideoError> {
        let previous_position = self.player.position_secs;
        self.player.step(dt);
        if self.player.position_secs < previous_position && self.open {
            self.request_seek(0.0);
        }
        self.drain_events();
        self.advance_due_frames();
        if let Some(message) = self.pending_error.take() {
            return Err(VideoError::Decoder(message));
        }
        Ok(())
    }

    pub fn latest_frame(&self) -> Option<&VideoFrame> {
        self.latest_frame.as_ref()
    }

    pub fn player(&self) -> &VideoPlayer {
        &self.player
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// True when the worker has signalled end-of-stream for the current
    /// generation (all frames decoded, nothing more coming until a seek).
    pub fn is_eos(&self) -> bool {
        self.eos
    }

    /// Frames received from the worker (all generations).
    pub fn frames_received(&self) -> u64 {
        self.frames_received
    }

    /// Frames dropped because they belonged to a superseded generation.
    pub fn frames_dropped_stale(&self) -> u64 {
        self.frames_dropped_stale
    }

    /// Frames buffered locally, waiting for the playhead to reach them.
    pub fn buffered_frames(&self) -> usize {
        self.buffer.len()
    }

    /// Shut the worker down and join it. After this the session can be
    /// re-opened only by spawning a new one. Joining waits for at most
    /// one in-flight frame read on the worker.
    pub fn close(&mut self) {
        if self.worker.is_some() {
            let _ = self.commands.send(WorkerCommand::Shutdown);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        self.open = false;
        self.player.stop();
        self.latest_frame = None;
        self.buffer.clear();
        self.eos = false;
        self.pending_error = None;
    }

    fn request_seek(&mut self, timestamp_secs: f32) {
        self.generation = self.generation.wrapping_add(1);
        self.buffer.clear();
        self.latest_frame = None;
        self.eos = false;
        self.pending_error = None;
        // Free the worker if it is blocked sending stale frames.
        self.drain_events();
        let _ = self
            .commands
            .send(WorkerCommand::Seek { timestamp_secs });
    }

    /// Non-blocking drain: move all currently available events into the
    /// local buffer, dropping stale generations.
    fn drain_events(&mut self) {
        loop {
            match self.events.try_recv() {
                Ok(WorkerEvent::Frame { generation, frame }) => {
                    if generation == self.generation {
                        self.frames_received += 1;
                        self.buffer.push_back(frame);
                    } else {
                        self.frames_dropped_stale += 1;
                    }
                }
                Ok(WorkerEvent::End { generation }) => {
                    if generation == self.generation {
                        self.eos = true;
                    }
                }
                Ok(WorkerEvent::Error { generation, message }) => {
                    if generation == self.generation {
                        self.pending_error = Some(message);
                        self.eos = true;
                    }
                }
                Ok(WorkerEvent::Opened { generation, .. }) => {
                    // A re-open verdict that arrived after `open` already
                    // consumed its own: adopt the newest generation.
                    self.generation = generation;
                }
                Ok(WorkerEvent::OpenFailed { .. }) => {
                    // Stray failure verdict for a superseded open.
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if self.open {
                        self.pending_error =
                            Some("decode worker thread ended unexpectedly".to_string());
                    }
                    break;
                }
            }
        }
    }

    fn advance_due_frames(&mut self) {
        let playhead = self.player.position_secs;
        while self
            .buffer
            .front()
            .is_some_and(|frame| frame.timestamp_secs <= playhead)
        {
            self.latest_frame = self.buffer.pop_front();
        }
    }
}

impl Drop for AsyncPlaybackSession {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MockDecoder, VideoAsset, VideoPlayer};

    fn frames() -> Vec<VideoFrame> {
        [0.0, 0.4, 0.9]
            .into_iter()
            .enumerate()
            .map(|(index, timestamp_secs)| VideoFrame {
                rgba: vec![index as u8; 4],
                width: 1,
                height: 1,
                timestamp_secs,
            })
            .collect()
    }

    fn session() -> AsyncPlaybackSession {
        let asset = VideoAsset::new("preview", "cutscenes/preview.mp4").unwrap();
        AsyncPlaybackSession::spawn(VideoPlayer::new(asset), MockDecoder::with_frames(frames()))
    }

    /// Drive the session until `condition` holds or the deadline passes.
    /// The loop only calls non-blocking `step`, so a stuck worker cannot
    /// hang the test — it fails the assertion instead.
    fn wait_until(
        session: &mut AsyncPlaybackSession,
        timeout: Duration,
        condition: impl Fn(&AsyncPlaybackSession) -> bool,
    ) -> bool {
        let start = std::time::Instant::now();
        while start.elapsed() < timeout {
            let _ = session.step(0.0);
            if condition(session) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        condition(session)
    }

    #[test]
    fn async_session_selects_frames_by_pts_like_the_sync_session() {
        let mut session = session();
        session.open().unwrap();
        assert!(session.is_open());
        assert_eq!(session.player().duration_secs, 0.9);
        assert!(wait_until(&mut session, Duration::from_secs(2), |s| {
            s.latest_frame()
                .is_some_and(|f| f.timestamp_secs == 0.0)
        }));
        session.play().unwrap();
        session.step(0.5).unwrap();
        assert!(wait_until(&mut session, Duration::from_secs(2), |s| {
            s.latest_frame()
                .is_some_and(|f| f.timestamp_secs == 0.4)
        }));
        session.pause();
        session.step(0.3).unwrap();
        assert_eq!(session.latest_frame().unwrap().timestamp_secs, 0.4);
        session.seek(1.0).unwrap();
        assert!(wait_until(&mut session, Duration::from_secs(2), |s| {
            s.player().state == crate::PlaybackState::Finished
                && s.latest_frame().is_some_and(|f| f.timestamp_secs == 0.9)
        }));
        session.stop().unwrap();
        assert!(wait_until(&mut session, Duration::from_secs(2), |s| {
            s.latest_frame()
                .is_some_and(|f| f.timestamp_secs == 0.0)
        }));
        session.close();
        assert!(!session.is_open());
    }

    #[test]
    fn async_session_seek_drops_stale_frames() {
        let mut session = session();
        session.open().unwrap();
        session.play().unwrap();
        // Seek twice in quick succession: only the latest generation's
        // frames may be displayed.
        session.seek(0.9).unwrap();
        session.seek(0.0).unwrap();
        assert!(wait_until(&mut session, Duration::from_secs(2), |s| {
            s.latest_frame()
                .is_some_and(|f| f.timestamp_secs == 0.0)
        }));
        assert_eq!(session.player().position_secs, 0.0);
        session.close();
    }

    /// A decoder that sleeps on every frame: proves `step` never waits
    /// for decode work, while frames still arrive over time.
    struct SlowDecoder {
        inner: MockDecoder,
        delay: Duration,
    }

    impl VideoDecoder for SlowDecoder {
        fn open(&mut self, path: &str) -> Result<(), VideoError> {
            self.inner.open(path)
        }
        fn next_frame(&mut self) -> Result<Option<VideoFrame>, VideoError> {
            std::thread::sleep(self.delay);
            self.inner.next_frame()
        }
        fn seek(&mut self, timestamp_secs: f32) -> Result<(), VideoError> {
            self.inner.seek(timestamp_secs)
        }
        fn close(&mut self) {
            self.inner.close();
        }
        fn duration_secs(&self) -> f32 {
            self.inner.duration_secs()
        }
        fn is_open(&self) -> bool {
            self.inner.is_open()
        }
    }

    #[test]
    fn step_never_blocks_on_a_slow_decoder() {
        let asset = VideoAsset::new("slow", "cutscenes/slow.mp4").unwrap();
        let decoder = SlowDecoder {
            inner: MockDecoder::with_frames(frames()),
            delay: Duration::from_millis(150),
        };
        let mut session = AsyncPlaybackSession::spawn(VideoPlayer::new(asset), decoder);
        session.open().unwrap();
        session.play().unwrap();
        // Ten steps while the worker is still decoding frame 1: every
        // step must return promptly (< 100 ms), far below the decoder's
        // 150 ms per-frame cost.
        for _ in 0..10 {
            let start = std::time::Instant::now();
            session.step(0.016).unwrap();
            assert!(
                start.elapsed() < Duration::from_millis(100),
                "step blocked on decode work: {:?}",
                start.elapsed()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        // …and the frames do still arrive on the worker's schedule:
        // keep advancing the playhead (the worker decodes at
        // 150 ms/frame, so the 0.9 s frame lands after ~1 s of wall
        // time). `wait_until` steps with dt 0 and cannot advance the
        // playhead, so this test drives it explicitly.
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            session.step(0.05).unwrap();
            if session
                .latest_frame()
                .is_some_and(|f| f.timestamp_secs == 0.9)
                && session.is_eos()
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "frames did not arrive on the worker's schedule"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(session.frames_received(), 3);
        session.close();
    }

    /// A decoder whose open always fails: proves `open` surfaces the
    /// failure instead of hanging on the worker.
    struct FailingDecoder;

    impl VideoDecoder for FailingDecoder {
        fn open(&mut self, _path: &str) -> Result<(), VideoError> {
            Err(VideoError::FileNotFound(
                "cutscenes/does-not-exist.mp4".into(),
            ))
        }
        fn next_frame(&mut self) -> Result<Option<VideoFrame>, VideoError> {
            Ok(None)
        }
        fn seek(&mut self, _t: f32) -> Result<(), VideoError> {
            Ok(())
        }
        fn close(&mut self) {}
        fn duration_secs(&self) -> f32 {
            0.0
        }
        fn is_open(&self) -> bool {
            false
        }
    }

    #[test]
    fn missing_file_fails_open_without_hanging() {
        let asset = VideoAsset::new("missing", "cutscenes/does-not-exist.mp4").unwrap();
        let mut session =
            AsyncPlaybackSession::spawn(VideoPlayer::new(asset), FailingDecoder);
        assert!(matches!(
            session.open(),
            Err(VideoError::Decoder(_)) | Err(VideoError::FileNotFound(_))
        ));
        session.close();
    }
}
