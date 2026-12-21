use std::{io, path::PathBuf};

/// An error from reading or writing a recording.
#[derive(Debug, thiserror::Error)]
pub enum FormatError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("I/O error: {0}")]
    Io(#[from] io::Error),

    #[error("{} already exists", .0.display())]
    Exists(PathBuf),

    #[error("the recording uses format version {found}; this build reads up to {supported}")]
    UnsupportedVersion { found: u32, supported: u32 },

    #[error("the file is not a .bbrec recording: {0}")]
    NotARecording(String),

    #[error("the recording is damaged: {0}")]
    Corrupt(String),
}
