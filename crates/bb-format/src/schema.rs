use std::collections::BTreeMap;

use bytes::Bytes;

/// The version of the `.bbrec` layout that this build writes and the newest it reads.
pub const FORMAT_VERSION: u32 = 1;

/// The protobuf package of the frames this build understands.
pub const SCHEMA_PACKAGE: &str = "sc.game.telemetry.v1";

/// The version of the Star Citizen SDK crates this build uses.
pub const SDK_CRATES_VERSION: &str = "0.2.0";

/// Identifies a `.bbrec` file, stored as SQLite `application_id` ("BBRC").
pub(crate) const APPLICATION_ID: i32 = 0x4242_5243;

pub(crate) const CREATE_TABLES: &str = "
CREATE TABLE meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE chunks (
    id           INTEGER PRIMARY KEY,
    first_index  INTEGER NOT NULL,
    frame_count  INTEGER NOT NULL,
    t_start_us   INTEGER NOT NULL,
    t_end_us     INTEGER NOT NULL,
    seq_start    INTEGER NOT NULL,
    seq_end      INTEGER NOT NULL,
    raw_bytes    INTEGER NOT NULL,
    data         BLOB NOT NULL
);
CREATE INDEX chunks_by_time ON chunks (t_start_us);
CREATE TABLE markers (
    id     INTEGER PRIMARY KEY,
    t_us   INTEGER NOT NULL,
    kind   TEXT NOT NULL,
    detail TEXT NOT NULL DEFAULT ''
);
CREATE TABLE actions (
    id   INTEGER PRIMARY KEY,
    t_us INTEGER NOT NULL,
    data BLOB NOT NULL
);
CREATE TABLE bookmarks (
    id         INTEGER PRIMARY KEY,
    kind       TEXT NOT NULL,
    t_start_us INTEGER NOT NULL,
    t_end_us   INTEGER,
    label      TEXT NOT NULL DEFAULT '',
    color      TEXT,
    note       TEXT NOT NULL DEFAULT '',
    source     TEXT NOT NULL DEFAULT 'manual'
);
";

/// Known marker kinds. A reader keeps kinds it doesn't know.
pub mod marker {
    /// The recorder opened a stream.
    pub const CONNECTED: &str = "connected";
    /// The stream ended or failed; the detail gives the reason.
    pub const DISCONNECTED: &str = "disconnected";
    /// The game rejected the passphrase.
    pub const UNAUTHENTICATED: &str = "unauthenticated";
    /// `FrameHeader.sequence` didn't rise: the game restarted its counter or frames came out of
    /// order. The detail gives the previous and received values.
    ///
    /// The sequence counts the game's own frames (about 4 per telemetry frame at 75 FPS), so a
    /// step larger than 1 is normal and not marked.
    pub const SEQUENCE_RESET: &str = "sequence_reset";
    /// More than [`STALL_THRESHOLD_US`] passed between two frames of one stream.
    pub const STALL: &str = "stall";
    /// Written by bb 0.1.0 for every sequence step other than +1. That was wrong: the sequence
    /// counts game frames. Readers should ignore it.
    pub const SEQUENCE_GAP: &str = "sequence_gap";

    /// A wait between frames longer than this is a [`STALL`]: five times the default interval.
    pub const STALL_THRESHOLD_US: u64 = 250_000;
    /// A frame's bytes didn't decode with the pinned schema. The frame is kept.
    pub const UNDECODABLE: &str = "undecodable";
    /// A note from the user or a tool.
    pub const NOTE: &str = "note";
}

/// A point event in a recording that is not a frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marker {
    pub t_us: u64,
    pub kind: String,
    pub detail: String,
}

/// An encoded `ListTriggerableActionsResponse` and when the recorder got it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionsSnapshot {
    pub t_us: u64,
    pub data: Bytes,
}

/// Free-form metadata of a recording, stored in the `meta` table.
///
/// The writer adds `format_version`, `schema`, `sdk_crates` and `created_unix_ms` itself, and
/// `frame_count`, `duration_us` and `finished` when it finishes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Meta(pub BTreeMap<String, String>);

impl Meta {
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets a key and returns `self`, for chaining.
    pub fn with(mut self, key: &str, value: impl Into<String>) -> Self {
        self.0.insert(key.to_owned(), value.into());
        self
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }
}
