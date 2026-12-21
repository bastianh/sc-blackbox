//! Writes a small synthetic recording for trying the replay server without a real session:
//! `cargo run -p bb-format --example sample -- sample.bbrec`
//!
//! 30 seconds at 20 frames a second. The heart rate climbs from 60 to 120 and back, so the SDK
//! quickstart example (`--example quickstart -- test`) shows it change.

use bb_format::{marker, Frame, Meta, Writer};
use bytes::Bytes;
use prost::Message;
use sc_telemetry_mock::sample_frames;
use sc_telemetry_proto::v1::FrameHeader;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).unwrap_or_else(|| "sample.bbrec".into());
    let mut writer = Writer::create(
        &path,
        &Meta::new()
            .with("source", "synthetic sample")
            .with("note", "heart rate 60 -> 120 -> 60"),
    )?;
    writer.add_marker(0, marker::CONNECTED, "")?;
    let count = 600;
    for (i, mut frame) in sample_frames(count).into_iter().enumerate() {
        let phase = i as f32 / count as f32;
        let rate = 60.0 + 60.0 * (1.0 - (2.0 * phase - 1.0).abs());
        if let Some(vitals) = frame.actor.as_mut().and_then(|a| a.vitals.as_mut()) {
            vitals.heart_rate = rate;
        }
        frame.header = Some(FrameHeader {
            sequence: i as u64 + 1,
            game_time_unix_ms: 1_767_225_600_000 + i as i64 * 50,
        });
        writer.push_frame(Frame::new(i as u64 * 50_000, Bytes::from(frame.encode_to_vec())))?;
    }
    let summary = writer.finish()?;
    println!("Wrote {} frames to {path}", summary.frames);
    Ok(())
}
