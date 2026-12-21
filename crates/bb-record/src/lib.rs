//! Records the telemetry stream of the game into a `.bbrec` file.
//!
//! [`Recorder`] dials the game, opens `TelemetryStream` with a pass-through codec and stores
//! every frame's raw bytes with its receive time. It never uses `sc-telemetry-client::stream`,
//! whose `watch` channel keeps only the newest frame. It marks connects, disconnects, stalls
//! and sequence resets, snapshots the triggerable action list, and reconnects after a failure
//! unless told not to. It never triggers a game action.
//!
//! While it records it can also run auto-bookmark rules on every frame, take bookmarks from a
//! hotkey, and keep the last few minutes in memory for an instant replay. It can do that
//! without writing a file at all.

mod replay;

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use bb_format::{bookmarks::source, marker, wire, Bookmark, FormatError, Frame, Summary, Writer};
use bb_rules::{Engine, RuleSet};
use bytes::Bytes;
use http::uri::PathAndQuery;
use prost::Message;
use sc_telemetry_client::{Link, Passphrase, MAX_MESSAGE_BYTES};
use sc_telemetry_proto::v1::ListTriggerableActionsResponse;
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;
use tonic::{client::Grpc, Code, Request};

pub use replay::{replay_file_name, ReplayBuffer, ReplaySnapshot};

/// How long the recorder waits before it dials again after a failure.
pub const RETRY_DELAY: Duration = Duration::from_secs(2);

/// Where and how to record.
#[derive(Clone, Debug, Default)]
pub struct RecordOptions {
    /// The address of the game's telemetry service, for example `127.0.0.1:2942`.
    pub addr: String,
    pub passphrase: Option<Passphrase>,
    /// Dial again after the stream fails or ends. Without it, recording stops at the first end.
    pub reconnect: bool,
    /// Auto-bookmark rules to run on every frame and marker.
    pub rules: Option<RuleSet>,
    /// Keep this much of the stream in memory for an instant replay.
    pub replay_window: Option<Duration>,
}

/// The recorder's connection state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LinkState {
    #[default]
    Connecting,
    Streaming,
    /// Waiting to dial again.
    Retrying,
    /// The game rejected the passphrase; the recorder stopped.
    Unauthenticated,
    Stopped,
}

/// Live statistics of a recording, published on a `watch` channel.
#[derive(Clone, Debug, Default)]
pub struct RecordStats {
    pub state: LinkState,
    pub frames: u64,
    pub bytes: u64,
    pub elapsed_us: u64,
    /// Waits longer than `marker::STALL_THRESHOLD_US` between two frames.
    pub stalls: u64,
    /// Times the sequence didn't rise.
    pub sequence_resets: u64,
    pub disconnects: u64,
    pub last_sequence: u64,
    pub last_error: Option<String>,
    /// Bookmarks made so far, by rules and by hand.
    pub bookmarks: u64,
    /// The label and time of the newest bookmark.
    pub last_bookmark: Option<(String, u64)>,
    /// The start of a hotkey range that is still open.
    pub range_open_since_us: Option<u64>,
    /// How much the instant-replay buffer holds.
    pub replay_us: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum RecordError {
    #[error(transparent)]
    Format(#[from] FormatError),
    #[error("the recording writer stopped unexpectedly")]
    WriterGone,
}

pub(crate) enum WriteOp {
    Frame(Frame),
    Marker(u64, &'static str, String),
    Actions(u64, Vec<u8>),
    Bookmark(Bookmark),
}

/// A running recording. Must be started in a Tokio runtime.
pub struct Recorder {
    stop: CancellationToken,
    stats: watch::Receiver<RecordStats>,
    /// Holds the writer channel weakly, so a recorder that stops on its own can finish.
    handle: Handle,
    range: Mutex<Option<(u64, String)>>,
    buffer: Option<Arc<Mutex<ReplayBuffer>>>,
    task: JoinHandle<Result<Option<Summary>, RecordError>>,
}

/// What the stream task and the handle both use.
#[derive(Clone)]
struct Shared {
    started: Instant,
    tx: mpsc::UnboundedSender<WriteOp>,
    stats: Arc<watch::Sender<RecordStats>>,
}

impl Shared {
    fn elapsed(&self) -> u64 {
        self.started.elapsed().as_micros() as u64
    }

    fn bookmark(&self, b: Bookmark) {
        emit_bookmark(&self.stats, &self.tx, b);
    }
}

struct Handle {
    started: Instant,
    tx: mpsc::WeakUnboundedSender<WriteOp>,
    stats: Arc<watch::Sender<RecordStats>>,
}

impl Handle {
    fn elapsed(&self) -> u64 {
        self.started.elapsed().as_micros() as u64
    }

    fn bookmark(&self, b: Bookmark) {
        if let Some(tx) = self.tx.upgrade() {
            emit_bookmark(&self.stats, &tx, b);
        }
    }
}

fn emit_bookmark(stats: &watch::Sender<RecordStats>, tx: &mpsc::UnboundedSender<WriteOp>, b: Bookmark) {
    stats.send_modify(|s| {
        s.bookmarks += 1;
        s.last_bookmark = Some((b.label.clone(), b.t_start_us));
    });
    let _ = tx.send(WriteOp::Bookmark(b));
}

impl Recorder {
    /// Starts recording into `writer`, or only into the instant-replay buffer when `writer` is
    /// `None` (then `options.replay_window` should be set).
    pub fn start(options: RecordOptions, writer: Option<Writer>) -> Self {
        let (stats_tx, stats) = watch::channel(RecordStats::default());
        let stop = CancellationToken::new();
        let (shared, buffer, task) = spawn(options, writer, stop.clone(), Arc::new(stats_tx));
        let handle = Handle {
            started: shared.started,
            tx: shared.tx.downgrade(),
            stats: Arc::clone(&shared.stats),
        };
        drop(shared);
        Self {
            stop,
            stats,
            handle,
            range: Mutex::new(None),
            buffer,
            task,
        }
    }

    pub fn stats(&self) -> RecordStats {
        let mut s = self.stats.borrow().clone();
        if let Some(buffer) = &self.buffer {
            s.replay_us = buffer.lock().expect("replay buffer").span_us();
        }
        s
    }

    /// A receiver that sees every published state.
    pub fn watch(&self) -> watch::Receiver<RecordStats> {
        self.stats.clone()
    }

    /// Time since the recording started, the clock that frames and bookmarks use.
    pub fn elapsed_us(&self) -> u64 {
        self.handle.elapsed()
    }

    /// Bookmarks the present moment.
    pub fn bookmark(&self, label: &str) -> Bookmark {
        let label = if label.trim().is_empty() { "Bookmark" } else { label.trim() };
        let b = Bookmark::point(self.elapsed_us(), label, source::HOTKEY);
        self.handle.bookmark(b.clone());
        b
    }

    /// Starts a range bookmark, or ends the one started before and returns it.
    pub fn toggle_range(&self, label: &str) -> Option<Bookmark> {
        let now = self.elapsed_us();
        let mut range = self.range.lock().expect("range lock");
        match range.take() {
            None => {
                let label = if label.trim().is_empty() { "Range" } else { label.trim() };
                *range = Some((now, label.to_owned()));
                self.handle.stats.send_modify(|s| s.range_open_since_us = Some(now));
                None
            }
            Some((start, label)) => {
                let b = Bookmark::range(start, now, label, source::HOTKEY);
                self.handle.stats.send_modify(|s| s.range_open_since_us = None);
                self.handle.bookmark(b.clone());
                Some(b)
            }
        }
    }

    /// What the instant-replay buffer holds now, if there is one.
    pub fn replay(&self) -> Option<ReplaySnapshot> {
        Some(self.buffer.as_ref()?.lock().expect("replay buffer").snapshot())
    }

    /// Whether the recorder stopped on its own (rejected passphrase, or no reconnect).
    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }

    /// Stops, closes an open hotkey range, finishes the file and returns its summary (`None`
    /// without a file).
    pub async fn stop(self) -> Result<Option<Summary>, RecordError> {
        if let Some((start, label)) = self.range.lock().expect("range lock").take() {
            self.handle
                .bookmark(Bookmark::range(start, self.handle.elapsed(), label, source::HOTKEY));
        }
        self.stop.cancel();
        self.task.await.map_err(|_| RecordError::WriterGone)?
    }
}

type Spawned = (
    Shared,
    Option<Arc<Mutex<ReplayBuffer>>>,
    JoinHandle<Result<Option<Summary>, RecordError>>,
);

fn spawn(
    options: RecordOptions,
    writer: Option<Writer>,
    stop: CancellationToken,
    stats: Arc<watch::Sender<RecordStats>>,
) -> Spawned {
    let (tx, rx) = mpsc::unbounded_channel();
    let buffer = options
        .replay_window
        .map(|w| Arc::new(Mutex::new(ReplayBuffer::new(w))));
    let writer_task = {
        let buffer = buffer.clone();
        tokio::task::spawn_blocking(move || write_loop(writer, buffer, rx))
    };
    let shared = Shared {
        started: Instant::now(),
        tx,
        stats,
    };
    let task = {
        let shared = shared.clone();
        tokio::spawn(async move {
            let engine = options.rules.as_ref().filter(|r| !r.is_empty()).map(Engine::new);
            let mut sink = Sink {
                shared: shared.clone(),
                engine,
            };
            run(&options, &stop, &mut sink).await;
            sink.finish();
            shared.stats.send_modify(|s| {
                if s.state != LinkState::Unauthenticated {
                    s.state = LinkState::Stopped;
                }
            });
            drop(sink);
            drop(shared);
            writer_task.await.map_err(|_| RecordError::WriterGone)?
        })
    };
    (shared, buffer, task)
}

/// Records until `stop` is cancelled, the game rejects the passphrase, or (without
/// `reconnect`) the stream ends. Then finishes the file and returns its summary.
///
/// SQLite writes run on a blocking thread, so a slow disk never stalls the stream. Use
/// [`Recorder`] for hotkey bookmarks and instant replay.
pub async fn record(
    options: RecordOptions,
    writer: Writer,
    stop: CancellationToken,
    stats: watch::Sender<RecordStats>,
) -> Result<Summary, RecordError> {
    let (shared, _buffer, task) = spawn(options, Some(writer), stop, Arc::new(stats));
    drop(shared);
    let summary = task.await.map_err(|_| RecordError::WriterGone)??;
    summary.ok_or(RecordError::WriterGone)
}

fn write_loop(
    mut writer: Option<Writer>,
    buffer: Option<Arc<Mutex<ReplayBuffer>>>,
    mut rx: mpsc::UnboundedReceiver<WriteOp>,
) -> Result<Option<Summary>, RecordError> {
    while let Some(op) = rx.blocking_recv() {
        if let Some(buffer) = &buffer {
            buffer.lock().expect("replay buffer").push(&op);
        }
        let Some(writer) = writer.as_mut() else {
            continue;
        };
        match op {
            WriteOp::Frame(frame) => writer.push_frame(frame)?,
            WriteOp::Marker(t, kind, detail) => writer.add_marker(t, kind, &detail)?,
            WriteOp::Actions(t, data) => writer.add_actions(t, &data)?,
            WriteOp::Bookmark(b) => {
                writer.add_bookmark(&b)?;
            }
        }
    }
    Ok(writer.map(Writer::finish).transpose()?)
}

/// Where the stream loop puts frames and markers: the writer thread, and the rules.
struct Sink {
    shared: Shared,
    engine: Option<Engine>,
}

impl Sink {
    fn elapsed(&self) -> u64 {
        self.shared.elapsed()
    }

    fn marker(&mut self, kind: &'static str, detail: String) {
        let t = self.elapsed();
        if let Some(engine) = &mut self.engine {
            for b in engine.marker(t, kind, &detail) {
                self.shared.bookmark(b);
            }
        }
        let _ = self.shared.tx.send(WriteOp::Marker(t, kind, detail));
    }

    /// Returns false if the writer is gone.
    fn frame(&mut self, frame: Frame) -> bool {
        if let Some(engine) = &mut self.engine {
            for b in engine.frame(frame.t_us, &frame.bytes) {
                self.shared.bookmark(b);
            }
        }
        self.shared.tx.send(WriteOp::Frame(frame)).is_ok()
    }

    /// Ends the ranges the rules still have open.
    fn finish(&mut self) {
        let t = self.elapsed();
        if let Some(engine) = &mut self.engine {
            for b in engine.finish(t) {
                self.shared.bookmark(b);
            }
        }
    }
}

async fn run(options: &RecordOptions, stop: &CancellationToken, sink: &mut Sink) {
    let stats = Arc::clone(&sink.shared.stats);
    loop {
        if stop.is_cancelled() {
            return;
        }
        stats.send_modify(|s| s.state = LinkState::Connecting);

        let ended = match sc_telemetry_client::connect(&options.addr, options.passphrase.as_ref()).await {
            Err(e) => Ended::Failed(e.to_string()),
            Ok(link) => stream_once(link, stop, sink).await,
        };

        match ended {
            Ended::Stopped => return,
            Ended::Unauthenticated(message) => {
                sink.marker(marker::UNAUTHENTICATED, message.clone());
                stats.send_modify(|s| {
                    s.state = LinkState::Unauthenticated;
                    s.last_error = Some(message);
                });
                return;
            }
            Ended::Closed => {
                sink.marker(marker::DISCONNECTED, "the game ended the stream".into());
                stats.send_modify(|s| {
                    s.disconnects += 1;
                    s.last_error = None;
                });
            }
            Ended::Failed(message) => {
                sink.marker(marker::DISCONNECTED, message.clone());
                stats.send_modify(|s| {
                    s.disconnects += 1;
                    s.last_error = Some(message);
                });
            }
        }

        if !options.reconnect {
            return;
        }
        stats.send_modify(|s| s.state = LinkState::Retrying);
        tokio::select! {
            _ = stop.cancelled() => return,
            _ = tokio::time::sleep(RETRY_DELAY) => {}
        }
    }
}

enum Ended {
    Stopped,
    Closed,
    Failed(String),
    Unauthenticated(String),
}

async fn stream_once(link: Link, stop: &CancellationToken, sink: &mut Sink) -> Ended {
    let stats = Arc::clone(&sink.shared.stats);
    // The action list arrives on its own call; a game with actions turned off may fail it.
    {
        let link = link.clone();
        let tx = sink.shared.tx.clone();
        let t = sink.elapsed();
        tokio::spawn(async move {
            if let Ok(actions) = sc_telemetry_client::list_triggerable_actions(&link).await {
                let data = ListTriggerableActionsResponse { actions }.encode_to_vec();
                let _ = tx.send(WriteOp::Actions(t, data));
            }
        });
    }

    let mut grpc = Grpc::new(link).max_decoding_message_size(MAX_MESSAGE_BYTES);
    if let Err(e) = grpc.ready().await {
        return Ended::Failed(format!("the connection is not ready: {e}"));
    }
    let path = PathAndQuery::from_static(wire::TELEMETRY_STREAM_PATH);
    // TelemetryStreamRequest has no fields, so its encoding is empty.
    let open = grpc.server_streaming(Request::new(Bytes::new()), path, wire::RawCodec);
    let mut stream = tokio::select! {
        _ = stop.cancelled() => return Ended::Stopped,
        result = open => match result {
            Ok(response) => response.into_inner(),
            Err(status) => return ended_by(status),
        },
    };

    sink.marker(marker::CONNECTED, String::new());
    stats.send_modify(|s| {
        s.state = LinkState::Streaming;
        s.last_error = None;
    });

    let mut last_sequence: Option<u64> = None;
    let mut last_t_us: Option<u64> = None;
    loop {
        let message = tokio::select! {
            _ = stop.cancelled() => return Ended::Stopped,
            message = stream.message() => message,
        };
        match message {
            Ok(Some(bytes)) => {
                let t_us = sink.elapsed();
                let frame = Frame::new(t_us, bytes);
                if !frame.decodes() {
                    sink.marker(marker::UNDECODABLE, format!("{} bytes", frame.bytes.len()));
                }
                // The sequence counts game frames, so it rises in steps of several. Only a
                // sequence that doesn't rise is worth a marker.
                let mut reset = false;
                if frame.sequence != 0 {
                    if let Some(last) = last_sequence {
                        if frame.sequence <= last {
                            reset = true;
                            sink.marker(
                                marker::SEQUENCE_RESET,
                                format!("{last} then {}", frame.sequence),
                            );
                        }
                    }
                    last_sequence = Some(frame.sequence);
                }
                let mut stall = false;
                if let Some(last_t) = last_t_us {
                    let wait = t_us.saturating_sub(last_t);
                    if wait > marker::STALL_THRESHOLD_US {
                        stall = true;
                        sink.marker(marker::STALL, format!("{} ms without a frame", wait / 1000));
                    }
                }
                last_t_us = Some(t_us);
                let len = frame.bytes.len() as u64;
                let sequence = frame.sequence;
                if !sink.frame(frame) {
                    return Ended::Failed("the recording writer stopped".into());
                }
                stats.send_modify(|s| {
                    s.frames += 1;
                    s.bytes += len;
                    s.elapsed_us = t_us;
                    s.last_sequence = sequence;
                    if reset {
                        s.sequence_resets += 1;
                    }
                    if stall {
                        s.stalls += 1;
                    }
                });
            }
            Ok(None) => return Ended::Closed,
            Err(status) => return ended_by(status),
        }
    }
}

fn ended_by(status: tonic::Status) -> Ended {
    if status.code() == Code::Unauthenticated {
        Ended::Unauthenticated(sc_telemetry_client::PASSPHRASE_HINT.to_owned())
    } else {
        Ended::Failed(format!("{:?}: {}", status.code(), status.message()))
    }
}
