use bytes::Bytes;
use sc_telemetry_proto::v1::FrameHeader;

/// One telemetry frame: the raw `TelemetryStreamResponse` bytes and when they arrived.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// Receive time, in microseconds since the start of the recording.
    pub t_us: u64,
    /// `FrameHeader.sequence`, or 0 when the frame has no header or doesn't decode.
    pub sequence: u64,
    /// `FrameHeader.game_time_unix_ms`, or 0 when the frame has no header or doesn't decode.
    pub game_time_unix_ms: i64,
    /// The encoded `TelemetryStreamResponse`, as received.
    pub bytes: Bytes,
}

/// Decodes only field 1 (`header`) of a `TelemetryStreamResponse`; prost skips the rest.
#[derive(Clone, PartialEq, prost::Message)]
struct HeaderOnly {
    #[prost(message, optional, tag = "1")]
    header: Option<FrameHeader>,
}

impl Frame {
    /// Makes a frame from raw bytes and reads its header. Bytes that don't decode still make a
    /// frame, with sequence and game time 0: a recording keeps what the game sent.
    pub fn new(t_us: u64, bytes: Bytes) -> Self {
        let header = <HeaderOnly as prost::Message>::decode(bytes.as_ref())
            .ok()
            .and_then(|h| h.header);
        Self {
            t_us,
            sequence: header.as_ref().map_or(0, |h| h.sequence),
            game_time_unix_ms: header.as_ref().map_or(0, |h| h.game_time_unix_ms),
            bytes,
        }
    }

    /// Whether the bytes decode as a `TelemetryStreamResponse` header (or have no header).
    pub fn decodes(&self) -> bool {
        <HeaderOnly as prost::Message>::decode(self.bytes.as_ref()).is_ok()
    }
}
