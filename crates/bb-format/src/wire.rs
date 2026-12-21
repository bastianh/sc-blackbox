//! A gRPC codec that passes message bytes through untouched, and the paths of
//! `GameTelemetryService`.
//!
//! The recorder decodes the stream with [`RawCodec`] so it stores exactly what the game sent,
//! and the replay server encodes with it so a client receives exactly what was recorded.

use bytes::{Buf, BufMut, Bytes};
use tonic::{
    codec::{Codec, DecodeBuf, Decoder, EncodeBuf, Encoder},
    Status,
};

/// The full gRPC name of the telemetry service.
pub const SERVICE_NAME: &str = "sc.game.telemetry.v1.GameTelemetryService";
pub const TELEMETRY_STREAM_PATH: &str = "/sc.game.telemetry.v1.GameTelemetryService/TelemetryStream";
pub const TRIGGER_GAME_ACTION_PATH: &str =
    "/sc.game.telemetry.v1.GameTelemetryService/TriggerGameAction";
pub const LIST_TRIGGERABLE_ACTIONS_PATH: &str =
    "/sc.game.telemetry.v1.GameTelemetryService/ListTriggerableActions";

/// Encodes and decodes messages as their raw protobuf bytes.
#[derive(Clone, Copy, Debug, Default)]
pub struct RawCodec;

impl Codec for RawCodec {
    type Encode = Bytes;
    type Decode = Bytes;
    type Encoder = RawCodec;
    type Decoder = RawCodec;

    fn encoder(&mut self) -> Self::Encoder {
        RawCodec
    }

    fn decoder(&mut self) -> Self::Decoder {
        RawCodec
    }
}

impl Encoder for RawCodec {
    type Item = Bytes;
    type Error = Status;

    fn encode(&mut self, item: Bytes, dst: &mut EncodeBuf<'_>) -> Result<(), Status> {
        dst.put(item);
        Ok(())
    }
}

impl Decoder for RawCodec {
    type Item = Bytes;
    type Error = Status;

    fn decode(&mut self, src: &mut DecodeBuf<'_>) -> Result<Option<Bytes>, Status> {
        let len = src.remaining();
        Ok(Some(src.copy_to_bytes(len)))
    }
}
