//! Edits a raw `TelemetryStreamResponse` without decoding it, so unknown fields survive.

use bytes::{Bytes, BytesMut};
use prost::Message;
use sc_telemetry_proto::v1::{
    ActorContract, ActorFrame, ActorState, ContractDetails, FrameHeader, TelemetryStreamResponse,
};

/// Field number of `TelemetryStreamResponse.header`.
const HEADER_FIELD: u64 = 1;

/// Replaces field 1 (`header`) with a new header and keeps every other byte as it was.
///
/// The new header goes first, as the game encodes it. Returns `None` when the bytes don't parse
/// as protobuf wire format; the caller then sends them unchanged.
pub fn replace_header(bytes: &[u8], sequence: u64, game_time_unix_ms: i64) -> Option<Bytes> {
    let header = TelemetryStreamResponse {
        header: Some(FrameHeader {
            sequence,
            game_time_unix_ms,
        }),
        ..TelemetryStreamResponse::default()
    }
    .encode_to_vec();

    let mut out = BytesMut::with_capacity(bytes.len() + header.len());
    out.extend_from_slice(&header);
    let mut rest = bytes;
    while !rest.is_empty() {
        let start = bytes.len() - rest.len();
        let key = prost::encoding::decode_varint(&mut rest).ok()?;
        let field = key >> 3;
        match key & 7 {
            0 => {
                prost::encoding::decode_varint(&mut rest).ok()?;
            }
            1 => rest = rest.get(8..)?,
            2 => {
                let len = usize::try_from(prost::encoding::decode_varint(&mut rest).ok()?).ok()?;
                rest = rest.get(len..)?;
            }
            5 => rest = rest.get(4..)?,
            // Groups (3, 4) are not proto3; anything else is not protobuf.
            _ => return None,
        }
        let end = bytes.len() - rest.len();
        if field != HEADER_FIELD {
            out.extend_from_slice(&bytes[start..end]);
        }
    }
    Some(out.freeze())
}

/// Appends the tracked contract's details to a frame that carries only its revision.
///
/// Protobuf merges a repeated message field: decoders fold the appended
/// `actor.state.tracked_contract` into the frame's own, and the frame's other bytes stay as
/// recorded. Proto3 doesn't encode default scalars, so nothing else is overwritten.
pub fn append_contract(bytes: &[u8], revision: u32, details: &ContractDetails) -> Bytes {
    let patch = TelemetryStreamResponse {
        actor: Some(ActorFrame {
            state: Some(ActorState {
                tracked_contract: Some(ActorContract {
                    revision,
                    details: Some(details.clone()),
                }),
                ..ActorState::default()
            }),
            ..ActorFrame::default()
        }),
        ..TelemetryStreamResponse::default()
    }
    .encode_to_vec();
    let mut out = BytesMut::with_capacity(bytes.len() + patch.len());
    out.extend_from_slice(bytes);
    out.extend_from_slice(&patch);
    out.freeze()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_telemetry_proto::v1::{ActorVitals, ContractObjective};

    fn frame_with_contract(details: Option<ContractDetails>) -> TelemetryStreamResponse {
        TelemetryStreamResponse {
            header: Some(FrameHeader {
                sequence: 7,
                game_time_unix_ms: 1000,
            }),
            actor: Some(ActorFrame {
                vitals: Some(ActorVitals {
                    heart_rate: 88.0,
                    ..ActorVitals::default()
                }),
                state: Some(ActorState {
                    uec_balance: 1234,
                    player_name: "pilot".into(),
                    tracked_contract: Some(ActorContract {
                        revision: 3,
                        details,
                    }),
                    ..ActorState::default()
                }),
                ..ActorFrame::default()
            }),
            ..TelemetryStreamResponse::default()
        }
    }

    #[test]
    fn replace_header_swaps_only_the_header_and_keeps_unknown_fields() {
        let mut bytes = frame_with_contract(None).encode_to_vec();
        bytes.extend_from_slice(&[0x98, 0x06, 0x01]); // unknown field 99
        let out = replace_header(&bytes, 500, 2000).expect("valid wire format");
        let decoded = TelemetryStreamResponse::decode(out.clone()).unwrap();
        assert_eq!(decoded.header.unwrap().sequence, 500);
        assert_eq!(decoded.header.unwrap().game_time_unix_ms, 2000);
        assert_eq!(decoded.actor, frame_with_contract(None).actor);
        assert!(out.ends_with(&[0x98, 0x06, 0x01]));
    }

    #[test]
    fn replace_header_adds_a_header_to_a_frame_without_one() {
        let frame = TelemetryStreamResponse::default();
        let out = replace_header(&frame.encode_to_vec(), 1, 2).unwrap();
        assert_eq!(
            TelemetryStreamResponse::decode(out).unwrap().header.unwrap().sequence,
            1
        );
    }

    #[test]
    fn replace_header_refuses_bytes_that_are_not_protobuf() {
        assert!(replace_header(&[0x0a, 0x05, 0x01], 1, 1).is_none(), "truncated");
    }

    #[test]
    fn append_contract_merges_details_into_the_frame() {
        let details = ContractDetails {
            contract_id: "c-1".into(),
            title: "Deliver cargo".into(),
            current_objective: Some(ContractObjective {
                text: "Go to the station".into(),
            }),
            objectives_total: 3,
            ..ContractDetails::default()
        };
        let bytes = frame_with_contract(None).encode_to_vec();
        let decoded = TelemetryStreamResponse::decode(append_contract(&bytes, 3, &details)).unwrap();
        assert_eq!(decoded, frame_with_contract(Some(details)));
    }
}
