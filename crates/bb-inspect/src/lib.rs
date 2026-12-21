//! Reads recorded frames for display.
//!
//! - [`frame_json`] turns a frame's raw bytes into a JSON tree with the schema's field names.
//! - [`readings`] gives the field catalog's text and number for each field with data, the same
//!   text the Telemetry Viewer and StarDeck show.
//! - [`Overview::build`] summarises a recording for a timeline: which parts of the frame are
//!   present when, state spans, events, and the numeric fields that have data.
//! - [`series`] gives the values of chosen catalog fields over time, for charts.
//! - [`ContractSources`] and [`all_readings`] add the tracked contract (mission), which the
//!   catalog doesn't cover, with the details the game sends only once per revision kept.
//! - [`find_change`] finds the next frame where the readings change; [`change_frames`] lists
//!   them all, with the frames that carry events.

mod change;
mod contract;
mod overview;

use std::sync::LazyLock;

use prost::Message;
use prost_reflect::{DescriptorPool, DynamicMessage, MessageDescriptor, SerializeOptions};
use sc_field_catalog::{FieldDef, Kind, Surface, Value, FIELDS};
use sc_telemetry_proto::v1::TelemetryStreamResponse;
use serde::Serialize;

pub use change::{change_frames, find_change};
pub use contract::{all_readings, contract_readings, ContractSources};
pub use overview::{series, EventMark, FieldInfo, Lane, Overview, Series, Span};

static POOL: LazyLock<DescriptorPool> = LazyLock::new(|| {
    DescriptorPool::decode(include_bytes!(concat!(env!("OUT_DIR"), "/telemetry.bin")).as_ref())
        .expect("the build compiled a valid descriptor set")
});

/// The schema of a frame, `TelemetryStreamResponse`, for reading frames by proto path.
pub fn frame_descriptor() -> MessageDescriptor {
    POOL.get_message_by_name("sc.game.telemetry.v1.TelemetryStreamResponse")
        .expect("the schema defines TelemetryStreamResponse")
}

/// A frame as JSON: proto field names, enum names, 64-bit numbers as numbers, and default
/// values shown. Fields the schema doesn't know are left out.
pub fn frame_json(bytes: &[u8]) -> Result<serde_json::Value, String> {
    let message = DynamicMessage::decode(frame_descriptor(), bytes).map_err(|e| e.to_string())?;
    let options = SerializeOptions::new()
        .stringify_64_bit_integers(false)
        .use_proto_field_name(true)
        .skip_default_fields(false);
    message
        .serialize_with_options(serde_json::value::Serializer, &options)
        .map_err(|e| e.to_string())
}

/// One catalog field in one frame.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Reading {
    pub id: &'static str,
    pub label: &'static str,
    pub long_label: Option<&'static str>,
    /// The catalog text with its unit, for example "1,250 m" or "ON".
    pub text: String,
    /// The number in display units, for charts. `None` for text and sentinels.
    pub number: Option<f64>,
}

/// The readings of every catalog field that has data in the frame, in catalog order.
pub fn readings(frame: &TelemetryStreamResponse) -> Vec<Reading> {
    FIELDS
        .iter()
        .filter_map(|def| {
            let value = def.read(frame)?;
            Some(Reading {
                id: def.id,
                label: def.label,
                long_label: def.long_label,
                text: sc_field_catalog::format(def, value, Surface::Title),
                number: number(def, value),
            })
        })
        .collect()
}

/// Decodes a frame with the generated types. Unknown fields are dropped.
pub fn decode(bytes: &[u8]) -> Option<TelemetryStreamResponse> {
    TelemetryStreamResponse::decode(bytes).ok()
}

/// A value as a number in display units: the catalog's transform applied, sentinels and
/// "unknown" zeros as `None`. Bools and availability are 0 or 1, enums their ordinal.
pub fn number(def: &FieldDef, value: Value<'_>) -> Option<f64> {
    let raw = match value {
        Value::F32(v) => f64::from(v),
        Value::I32(v) => f64::from(v),
        Value::U32(v) => f64::from(v),
        Value::I64(v) => v as f64,
        Value::Gauge { current, .. } => f64::from(current),
        Value::Bool(v) => return Some(f64::from(u8::from(v))),
        Value::Availability { enabled, active } => {
            return enabled.then(|| f64::from(u8::from(active)));
        }
        Value::Enum { ordinal, .. } => return Some(f64::from(ordinal)),
        Value::Str(_) => return None,
    };
    if !raw.is_finite() || (raw == 0.0 && def.zero_sentinel.is_some()) {
        return None;
    }
    if def
        .sentinel
        .is_some_and(|s| s.abs_ge.is_some_and(|limit| raw.abs() >= limit))
    {
        return None;
    }
    Some(def.transform.map_or(raw, |t| raw * t.multiply))
}

/// Whether a catalog field charts as a line (numbers) rather than steps (states).
pub fn is_continuous(def: &FieldDef) -> bool {
    matches!(def.kind, Kind::Scalar | Kind::Ratio01 | Kind::Gauge | Kind::Count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_telemetry_mock::sample_frames;

    #[test]
    fn json_uses_proto_names_and_keeps_defaults() {
        let frame = &sample_frames(3)[2];
        let json = frame_json(&frame.encode_to_vec()).unwrap();
        assert_eq!(json["actor"]["vitals"]["heart_rate"], 62.0);
        assert_eq!(json["actor"]["vitals"]["intoxication_level"], 0, "defaults are shown");
        assert!(json.get("vehicle").is_none(), "absent sub-frames stay absent");
    }

    #[test]
    fn readings_come_from_the_catalog() {
        let frame = &sample_frames(1)[0];
        let readings = readings(frame);
        let heart = readings.iter().find(|r| r.id == "heart_rate").expect("heart_rate has data");
        assert_eq!(heart.number, Some(60.0));
        assert!(heart.text.contains("60"), "{}", heart.text);
    }
}
