//! The SDK capture format of `sc_telemetry_mock::capture`: varint-length-delimited
//! `TelemetryStreamResponse` records with no header and no timestamps.
//!
//! These functions copy the raw bytes and never decode a frame, so unknown fields survive.

use std::{
    fs,
    io::{self, Write},
    path::Path,
};

use bytes::Bytes;

use crate::{FormatError, Frame};

/// The SDK capture interval to assume on import: the game's default stream interval.
pub const DEFAULT_INTERVAL_US: u64 = 50_000;

/// Reads an SDK capture file. Frame `i` gets the receive time `i * interval_us`.
pub fn import(path: impl AsRef<Path>, interval_us: u64) -> Result<Vec<Frame>, FormatError> {
    let data = Bytes::from(fs::read(path)?);
    let mut frames = Vec::new();
    let mut pos = 0;
    while pos < data.len() {
        let mut rest = &data[pos..];
        let before = rest.len();
        let len = prost::decode_length_delimiter(&mut rest).map_err(|e| {
            FormatError::Corrupt(format!("capture record {}: {e}", frames.len()))
        })?;
        pos += before - rest.len();
        if data.len() - pos < len {
            return Err(FormatError::Corrupt(format!(
                "capture record {} is truncated",
                frames.len()
            )));
        }
        let bytes = data.slice(pos..pos + len);
        pos += len;
        frames.push(Frame::new(frames.len() as u64 * interval_us, bytes));
    }
    Ok(frames)
}

/// Writes frames as an SDK capture, which `MockServer::builder().replay_file(path)` replays.
pub fn export<'a>(
    path: impl AsRef<Path>,
    frames: impl IntoIterator<Item = &'a Frame>,
) -> Result<u64, FormatError> {
    let mut out = io::BufWriter::new(fs::File::create(path)?);
    let mut count = 0;
    let mut len_buf = Vec::with_capacity(10);
    for frame in frames {
        len_buf.clear();
        prost::encode_length_delimiter(frame.bytes.len(), &mut len_buf)
            .map_err(|e| FormatError::Corrupt(e.to_string()))?;
        out.write_all(&len_buf)?;
        out.write_all(&frame.bytes)?;
        count += 1;
    }
    out.flush()?;
    Ok(count)
}
