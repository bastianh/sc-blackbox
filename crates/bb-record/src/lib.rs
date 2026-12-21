//! Records the telemetry stream of the game into a `.bbrec` file.
//!
//! [`record`] dials the game, opens `TelemetryStream` with a pass-through codec and stores
//! every frame's raw bytes with its receive time. It never uses `sc-telemetry-client::stream`,
//! whose `watch` channel keeps only the newest frame. It marks connects, disconnects and
//! stalls and sequence resets, snapshots the triggerable action list, and reconnects after a failure unless
//! told not to. It never triggers a game action.

use std::time::{Duration, Instant};

use bb_format::{marker, wire, Frame, FormatError, Summary, Writer};
use bytes::Bytes;
use http::uri::PathAndQuery;
use prost::Message;
use sc_telemetry_client::{Link, Passphrase, MAX_MESSAGE_BYTES};
use sc_telemetry_proto::v1::ListTriggerableActionsResponse;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use tonic::{client::Grpc, Code, Request};

/// How long the recorder waits before it dials again after a failure.
pub const RETRY_DELAY: Duration = Duration::from_secs(2);

/// Where and how to record.
#[derive(Clone, Debug)]
pub struct RecordOptions {
    /// The address of the game's telemetry service, for example `127.0.0.1:2942`.
    pub addr: String,
    pub passphrase: Option<Passphrase>,
    /// Dial again after the stream fails or ends. Without it, recording stops at the first end.
    pub reconnect: bool,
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
}

#[derive(Debug, thiserror::Error)]
pub enum RecordError {
    #[error(transparent)]
    Format(#[from] FormatError),
    #[error("the recording writer stopped unexpectedly")]
    WriterGone,
}

enum WriteOp {
    Frame(Frame),
    Marker(u64, &'static str, String),
    Actions(u64, Vec<u8>),
}

/// Records until `stop` is cancelled, the game rejects the passphrase, or (without
/// `reconnect`) the stream ends. Then finishes the file and returns its summary.
///
/// SQLite writes run on a blocking thread, so a slow disk never stalls the stream.
pub async fn record(
    options: RecordOptions,
    writer: Writer,
    stop: CancellationToken,
    stats: watch::Sender<RecordStats>,
) -> Result<Summary, RecordError> {
    let (tx, rx) = mpsc::unbounded_channel();
    let writer_task = tokio::task::spawn_blocking(move || write_loop(writer, rx));

    let started = Instant::now();
    let elapsed = move || started.elapsed().as_micros() as u64;
    run(&options, &stop, &stats, &tx, elapsed).await;

    stats.send_modify(|s| {
        if s.state != LinkState::Unauthenticated {
            s.state = LinkState::Stopped;
        }
    });
    drop(tx);
    writer_task.await.map_err(|_| RecordError::WriterGone)?
}

fn write_loop(mut writer: Writer, mut rx: mpsc::UnboundedReceiver<WriteOp>) -> Result<Summary, RecordError> {
    while let Some(op) = rx.blocking_recv() {
        match op {
            WriteOp::Frame(frame) => writer.push_frame(frame)?,
            WriteOp::Marker(t, kind, detail) => writer.add_marker(t, kind, &detail)?,
            WriteOp::Actions(t, data) => writer.add_actions(t, &data)?,
        }
    }
    Ok(writer.finish()?)
}

async fn run(
    options: &RecordOptions,
    stop: &CancellationToken,
    stats: &watch::Sender<RecordStats>,
    tx: &mpsc::UnboundedSender<WriteOp>,
    elapsed: impl Fn() -> u64,
) {
    let marker = |kind: &'static str, detail: String| {
        let _ = tx.send(WriteOp::Marker(elapsed(), kind, detail));
    };

    loop {
        if stop.is_cancelled() {
            return;
        }
        stats.send_modify(|s| s.state = LinkState::Connecting);

        let ended = match sc_telemetry_client::connect(&options.addr, options.passphrase.as_ref()).await {
            Err(e) => Ended::Failed(e.to_string()),
            Ok(link) => stream_once(link, stop, stats, tx, &elapsed, &marker).await,
        };

        match ended {
            Ended::Stopped => return,
            Ended::Unauthenticated(message) => {
                marker(marker::UNAUTHENTICATED, message.clone());
                stats.send_modify(|s| {
                    s.state = LinkState::Unauthenticated;
                    s.last_error = Some(message);
                });
                return;
            }
            Ended::Closed => {
                marker(marker::DISCONNECTED, "the game ended the stream".into());
                stats.send_modify(|s| {
                    s.disconnects += 1;
                    s.last_error = None;
                });
            }
            Ended::Failed(message) => {
                marker(marker::DISCONNECTED, message.clone());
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

async fn stream_once(
    link: Link,
    stop: &CancellationToken,
    stats: &watch::Sender<RecordStats>,
    tx: &mpsc::UnboundedSender<WriteOp>,
    elapsed: &impl Fn() -> u64,
    marker: &impl Fn(&'static str, String),
) -> Ended {
    // The action list arrives on its own call; a game with actions turned off may fail it.
    {
        let link = link.clone();
        let tx = tx.clone();
        let t = elapsed();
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

    marker(marker::CONNECTED, String::new());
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
                let t_us = elapsed();
                let frame = Frame::new(t_us, bytes);
                if !frame.decodes() {
                    marker(marker::UNDECODABLE, format!("{} bytes", frame.bytes.len()));
                }
                // The sequence counts game frames, so it rises in steps of several. Only a
                // sequence that doesn't rise is worth a marker.
                let mut reset = false;
                if frame.sequence != 0 {
                    if let Some(last) = last_sequence {
                        if frame.sequence <= last {
                            reset = true;
                            marker(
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
                        marker(marker::STALL, format!("{} ms without a frame", wait / 1000));
                    }
                }
                last_t_us = Some(t_us);
                let len = frame.bytes.len() as u64;
                let sequence = frame.sequence;
                if tx.send(WriteOp::Frame(frame)).is_err() {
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
