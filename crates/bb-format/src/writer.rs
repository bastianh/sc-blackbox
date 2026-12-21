use std::{
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use rusqlite::{params, Connection};

use crate::{
    schema::{APPLICATION_ID, CREATE_TABLES},
    Bookmark, FormatError, Frame, Meta, FORMAT_VERSION, SCHEMA_PACKAGE, SDK_CRATES_VERSION,
};

/// A chunk closes when it spans this much time...
const CHUNK_MAX_SPAN_US: u64 = 1_000_000;
/// ...holds this many frames...
const CHUNK_MAX_FRAMES: usize = 256;
/// ...or this many raw bytes, whichever comes first.
const CHUNK_MAX_RAW_BYTES: usize = 4 * 1024 * 1024;
/// zstd level for chunks: fast, and frames repeat a lot.
const ZSTD_LEVEL: i32 = 3;

/// What a finished recording holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub frames: u64,
    pub duration_us: u64,
    pub markers: u64,
    pub raw_bytes: u64,
    pub stored_bytes: u64,
}

/// Creates a recording and appends to it. Frames go to disk one chunk (about a second) at a
/// time, each in its own transaction, so a crash loses at most the open chunk.
///
/// Call [`Writer::finish`] at the end. Dropping a writer flushes the open chunk but leaves the
/// recording marked as unfinished.
pub struct Writer {
    conn: Connection,
    path: PathBuf,
    pending: Vec<Frame>,
    pending_raw: usize,
    next_index: u64,
    summary: Summary,
    finished: bool,
}

impl Writer {
    /// Creates a new recording at `path` with `meta`. Fails with [`FormatError::Exists`] if the
    /// file is already there.
    pub fn create(path: impl AsRef<Path>, meta: &Meta) -> Result<Self, FormatError> {
        let path = path.as_ref().to_path_buf();
        if path.exists() {
            return Err(FormatError::Exists(path));
        }
        let conn = Connection::open(&path)?;
        conn.pragma_update(None, "application_id", APPLICATION_ID)?;
        conn.pragma_update(None, "user_version", FORMAT_VERSION)?;
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get::<_, String>(0))?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(CREATE_TABLES)?;

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let mut all = meta.clone();
        all = all
            .with("format_version", FORMAT_VERSION.to_string())
            .with("schema", SCHEMA_PACKAGE)
            .with("sdk_crates", SDK_CRATES_VERSION)
            .with("created_unix_ms", now_ms.to_string())
            .with("finished", "0");
        {
            let mut insert = conn.prepare("INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)")?;
            for (key, value) in &all.0 {
                insert.execute(params![key, value])?;
            }
        }

        Ok(Self {
            conn,
            path,
            pending: Vec::new(),
            pending_raw: 0,
            next_index: 0,
            summary: Summary::default(),
            finished: false,
        })
    }

    /// The path of the recording.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Frames written so far, including the open chunk.
    pub fn frame_count(&self) -> u64 {
        self.summary.frames
    }

    /// Appends a frame. Frames must come in receive-time order.
    pub fn push_frame(&mut self, frame: Frame) -> Result<(), FormatError> {
        if let Some(first) = self.pending.first() {
            if frame.t_us.saturating_sub(first.t_us) >= CHUNK_MAX_SPAN_US
                || self.pending.len() >= CHUNK_MAX_FRAMES
                || self.pending_raw + frame.bytes.len() > CHUNK_MAX_RAW_BYTES
            {
                self.flush()?;
            }
        }
        self.summary.frames += 1;
        self.summary.duration_us = self.summary.duration_us.max(frame.t_us);
        self.summary.raw_bytes += frame.bytes.len() as u64;
        self.pending_raw += frame.bytes.len();
        self.pending.push(frame);
        Ok(())
    }

    /// Adds a marker, such as [`crate::marker::DISCONNECTED`].
    pub fn add_marker(&mut self, t_us: u64, kind: &str, detail: &str) -> Result<(), FormatError> {
        self.conn.execute(
            "INSERT INTO markers (t_us, kind, detail) VALUES (?1, ?2, ?3)",
            params![t_us as i64, kind, detail],
        )?;
        self.summary.markers += 1;
        Ok(())
    }

    /// Stores an encoded `ListTriggerableActionsResponse`.
    pub fn add_actions(&mut self, t_us: u64, data: &[u8]) -> Result<(), FormatError> {
        self.conn.execute(
            "INSERT INTO actions (t_us, data) VALUES (?1, ?2)",
            params![t_us as i64, data],
        )?;
        Ok(())
    }

    /// Adds a bookmark and returns its id.
    pub fn add_bookmark(&mut self, bookmark: &Bookmark) -> Result<i64, FormatError> {
        crate::bookmarks::insert(&self.conn, bookmark)
    }

    /// Writes the open chunk, if any, in one transaction.
    pub fn flush(&mut self) -> Result<(), FormatError> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let mut raw = Vec::with_capacity(self.pending_raw + self.pending.len() * 12);
        for frame in &self.pending {
            raw.extend_from_slice(&frame.t_us.to_le_bytes());
            let len = u32::try_from(frame.bytes.len())
                .map_err(|_| FormatError::Corrupt("a frame is larger than 4 GiB".into()))?;
            raw.extend_from_slice(&len.to_le_bytes());
            raw.extend_from_slice(&frame.bytes);
        }
        let data = zstd::bulk::compress(&raw, ZSTD_LEVEL)?;

        let first = &self.pending[0];
        let last = &self.pending[self.pending.len() - 1];
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO chunks (first_index, frame_count, t_start_us, t_end_us, seq_start, seq_end, raw_bytes, data)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                self.next_index as i64,
                self.pending.len() as i64,
                first.t_us as i64,
                last.t_us as i64,
                first.sequence as i64,
                last.sequence as i64,
                raw.len() as i64,
                data,
            ],
        )?;
        tx.commit()?;

        self.summary.stored_bytes += data.len() as u64;
        self.next_index += self.pending.len() as u64;
        self.pending.clear();
        self.pending_raw = 0;
        Ok(())
    }

    /// Writes the open chunk, records the totals, marks the recording finished and folds the WAL
    /// back into the one file.
    pub fn finish(mut self) -> Result<Summary, FormatError> {
        self.finish_inner()?;
        Ok(self.summary.clone())
    }

    fn finish_inner(&mut self) -> Result<(), FormatError> {
        self.flush()?;
        let mut update = self
            .conn
            .prepare("INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)")?;
        update.execute(params!["frame_count", self.summary.frames.to_string()])?;
        update.execute(params!["duration_us", self.summary.duration_us.to_string()])?;
        update.execute(params!["finished", "1"])?;
        drop(update);
        self.conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        self.conn
            .pragma_update_and_check(None, "journal_mode", "DELETE", |row| row.get::<_, String>(0))?;
        self.finished = true;
        Ok(())
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.flush();
        }
    }
}
