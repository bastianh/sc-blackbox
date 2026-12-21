//! The `.bbrec` recording format.
//!
//! A recording is one SQLite file. Frames are stored as the raw wire bytes of each
//! `TelemetryStreamResponse`, exactly as the game sent them, so fields that the pinned schema
//! doesn't know survive a record and replay. Each frame carries its receive time in
//! microseconds since the start of the recording.
//!
//! - [`Writer`] creates a recording and appends frames, markers and action-list snapshots.
//! - [`Recording::open`] reads a whole recording into memory; [`Info::read`] reads only its summary.
//! - [`capture`] imports and exports the SDK capture format used by `sc-telemetry-mock`.
//! - [`wire`] holds the pass-through gRPC codec and the service paths.
//! - [`bookmarks`] lists and edits the bookmarks of a written recording.

pub mod bookmarks;
pub mod capture;
mod error;
mod frame;
mod reader;
mod schema;
pub mod wire;
mod writer;

pub use bookmarks::Bookmark;
pub use error::FormatError;
pub use frame::Frame;
pub use reader::{Info, Recording};
pub use schema::{marker, ActionsSnapshot, Marker, Meta, FORMAT_VERSION, SCHEMA_PACKAGE, SDK_CRATES_VERSION};
pub use writer::{Summary, Writer};
