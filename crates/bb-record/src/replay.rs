//! Instant replay: the last few minutes of the stream, kept in memory and saved on demand.

use std::{collections::VecDeque, path::Path, sync::Arc, time::Duration};

use bb_format::{ActionsSnapshot, Bookmark, FormatError, Frame, Marker, Meta, Summary, Writer};
use bytes::Bytes;
use prost::Message;
use sc_telemetry_client::ContractLatch;
use sc_telemetry_proto::v1::{
    ActorContract, ActorFrame, ActorState, ContractDetails, TelemetryStreamResponse,
};

use crate::WriteOp;

/// The newest frames of a live stream, no older than a time window, with the markers,
/// bookmarks and action list that go with them.
#[derive(Debug)]
pub struct ReplayBuffer {
    window_us: u64,
    frames: VecDeque<Frame>,
    markers: VecDeque<Marker>,
    bookmarks: VecDeque<Bookmark>,
    actions: Option<ActionsSnapshot>,
    /// The contract details a client watching from the start would hold at the oldest frame
    /// kept. The game sends them only when the revision changes, which may be before the window.
    evicted: ContractLatch,
}

impl ReplayBuffer {
    pub fn new(window: Duration) -> Self {
        Self {
            window_us: window.as_micros() as u64,
            frames: VecDeque::new(),
            markers: VecDeque::new(),
            bookmarks: VecDeque::new(),
            actions: None,
            evicted: ContractLatch::default(),
        }
    }

    pub(crate) fn push(&mut self, op: &WriteOp) {
        match op {
            WriteOp::Frame(frame) => {
                self.frames.push_back(frame.clone());
                self.trim();
            }
            WriteOp::Marker(t_us, kind, detail) => self.markers.push_back(Marker {
                t_us: *t_us,
                kind: (*kind).to_owned(),
                detail: detail.clone(),
            }),
            WriteOp::Actions(t_us, data) => {
                self.actions = Some(ActionsSnapshot {
                    t_us: *t_us,
                    data: Bytes::from(data.clone()),
                });
            }
            WriteOp::Bookmark(b) => self.bookmarks.push_back(b.clone()),
        }
    }

    fn trim(&mut self) {
        let Some(newest) = self.frames.back() else {
            return;
        };
        let cutoff = newest.t_us.saturating_sub(self.window_us);
        while self.frames.front().is_some_and(|f| f.t_us < cutoff) {
            let old = self.frames.pop_front().expect("checked");
            if let Ok(decoded) = TelemetryStreamResponse::decode(old.bytes.as_ref()) {
                self.evicted.absorb(&decoded);
            }
        }
        let oldest = self.frames.front().map_or(cutoff, |f| f.t_us);
        while self.markers.front().is_some_and(|m| m.t_us < oldest) {
            self.markers.pop_front();
        }
        self.bookmarks
            .retain(|b| b.t_end_us.unwrap_or(b.t_start_us) >= oldest);
    }

    /// The time from the oldest to the newest frame kept.
    pub fn span_us(&self) -> u64 {
        match (self.frames.front(), self.frames.back()) {
            (Some(a), Some(b)) => b.t_us - a.t_us,
            _ => 0,
        }
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    /// A copy of what the buffer holds now, to save without holding up the recorder. Frames
    /// share their bytes, so this is cheap.
    pub fn snapshot(&self) -> ReplaySnapshot {
        let prime = self
            .evicted
            .current()
            .filter(|kept| !kept.pending())
            .and_then(|kept| Some((kept.revision, Arc::clone(kept.details.as_ref()?))));
        ReplaySnapshot {
            frames: self.frames.iter().cloned().collect(),
            markers: self.markers.iter().cloned().collect(),
            bookmarks: self.bookmarks.iter().cloned().collect(),
            actions: self.actions.clone(),
            prime,
        }
    }
}

/// What an instant-replay buffer held at one moment.
#[derive(Clone, Debug)]
pub struct ReplaySnapshot {
    frames: Vec<Frame>,
    markers: Vec<Marker>,
    bookmarks: Vec<Bookmark>,
    actions: Option<ActionsSnapshot>,
    prime: Option<(u32, Arc<ContractDetails>)>,
}

impl ReplaySnapshot {
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    pub fn duration_us(&self) -> u64 {
        match (self.frames.first(), self.frames.last()) {
            (Some(a), Some(b)) => b.t_us - a.t_us,
            _ => 0,
        }
    }

    /// Writes a new recording that starts at the oldest frame kept, at time 0.
    ///
    /// If the contract details were sent before the window, the first frame gets them
    /// appended, as the replay server would hand them to a client that joins late; the meta key
    /// `primed_first_frame` says so. Fails if the buffer is empty or `path` exists.
    pub fn save(&self, path: impl AsRef<Path>, meta: &Meta) -> Result<Summary, FormatError> {
        let Some(first) = self.frames.first() else {
            return Err(FormatError::Corrupt("the instant replay buffer is empty".into()));
        };
        let base = first.t_us;
        let first_bytes = self.primed_first(&first.bytes);
        let meta = meta
            .clone()
            .with("instant_replay", "1")
            .with("offset_us", base.to_string())
            .with("primed_first_frame", if first_bytes.is_some() { "1" } else { "0" });

        let mut writer = Writer::create(path, &meta)?;
        if let Some(actions) = &self.actions {
            writer.add_actions(actions.t_us.saturating_sub(base), &actions.data)?;
        }
        for (i, frame) in self.frames.iter().enumerate() {
            let bytes = match (&first_bytes, i) {
                (Some(primed), 0) => primed.clone(),
                _ => frame.bytes.clone(),
            };
            writer.push_frame(Frame::new(frame.t_us - base, bytes))?;
        }
        for m in self.markers.iter().filter(|m| m.t_us >= base) {
            writer.add_marker(m.t_us - base, &m.kind, &m.detail)?;
        }
        for b in &self.bookmarks {
            let mut b = b.clone();
            b.t_start_us = b.t_start_us.max(base) - base;
            b.t_end_us = b.t_end_us.map(|t| t.max(base) - base);
            writer.add_bookmark(&b)?;
        }
        writer.finish()
    }

    /// The first frame with the latched contract details appended, if it needs them.
    fn primed_first(&self, bytes: &Bytes) -> Option<Bytes> {
        let (revision, details) = self.prime.as_ref()?;
        let decoded = TelemetryStreamResponse::decode(bytes.as_ref()).ok()?;
        let carried = decoded.actor?.state?.tracked_contract?;
        if carried.details.is_some() || carried.revision != *revision {
            return None;
        }
        // Concatenated protobuf messages merge: this adds the details and changes nothing else.
        let extra = TelemetryStreamResponse {
            actor: Some(ActorFrame {
                state: Some(ActorState {
                    tracked_contract: Some(ActorContract {
                        revision: *revision,
                        details: Some((**details).clone()),
                    }),
                    ..ActorState::default()
                }),
                ..ActorFrame::default()
            }),
            ..TelemetryStreamResponse::default()
        };
        let mut out = bytes.to_vec();
        extra.encode(&mut out).ok()?;
        Some(Bytes::from(out))
    }
}

/// A file name for an instant replay saved now: `replay-YYYYMMDD-HHMMSSZ.bbrec` (UTC).
pub fn replay_file_name() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "replay-{year:04}{month:02}{day:02}-{:02}{:02}{:02}Z.bbrec",
        rest / 3600,
        (rest / 60) % 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn file_names_carry_the_utc_time() {
        let name = super::replay_file_name();
        assert!(name.starts_with("replay-20") && name.ends_with("Z.bbrec") && name.len() == 29, "{name}");
    }
}
