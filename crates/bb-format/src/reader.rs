use std::{collections::BTreeMap, path::Path};

use bytes::Bytes;
use rusqlite::{Connection, OpenFlags};

use crate::{
    schema::APPLICATION_ID, ActionsSnapshot, Bookmark, FormatError, Frame, Marker, Meta,
    FORMAT_VERSION,
};

fn open(path: &Path) -> Result<Connection, FormatError> {
    if !path.is_file() {
        return Err(FormatError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("{} not found", path.display()),
        )));
    }
    // Read-write without create, so SQLite can replay the WAL of a recording that was cut short.
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let app_id: i32 = conn
        .query_row("PRAGMA application_id", [], |r| r.get(0))
        .map_err(|e| FormatError::NotARecording(e.to_string()))?;
    if app_id != APPLICATION_ID {
        return Err(FormatError::NotARecording(format!(
            "{} has no .bbrec signature",
            path.display()
        )));
    }
    let version: u32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version > FORMAT_VERSION {
        return Err(FormatError::UnsupportedVersion {
            found: version,
            supported: FORMAT_VERSION,
        });
    }
    Ok(conn)
}

fn read_meta(conn: &Connection) -> Result<Meta, FormatError> {
    let mut stmt = conn.prepare("SELECT key, value FROM meta")?;
    let map = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    Ok(Meta(map))
}

/// A whole recording, in memory.
#[derive(Clone, Debug, Default)]
pub struct Recording {
    pub meta: Meta,
    pub frames: Vec<Frame>,
    pub markers: Vec<Marker>,
    pub actions: Vec<ActionsSnapshot>,
    /// By start time.
    pub bookmarks: Vec<Bookmark>,
}

impl Recording {
    /// Reads every frame, marker and action snapshot of the recording at `path`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, FormatError> {
        let conn = open(path.as_ref())?;
        let meta = read_meta(&conn)?;

        let mut frames = Vec::new();
        let mut stmt = conn.prepare(
            "SELECT first_index, frame_count, raw_bytes, data FROM chunks ORDER BY first_index",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let first_index: i64 = row.get(0)?;
            let frame_count: i64 = row.get(1)?;
            let raw_bytes: i64 = row.get(2)?;
            let data: Vec<u8> = row.get(3)?;
            if first_index as usize != frames.len() {
                return Err(FormatError::Corrupt(format!(
                    "chunk starts at frame {first_index}, expected {}",
                    frames.len()
                )));
            }
            let raw = zstd::bulk::decompress(&data, raw_bytes as usize)?;
            let before = frames.len();
            decode_chunk(Bytes::from(raw), &mut frames)?;
            if frames.len() - before != frame_count as usize {
                return Err(FormatError::Corrupt(format!(
                    "chunk at frame {first_index} holds {} frames, expected {frame_count}",
                    frames.len() - before
                )));
            }
        }

        let markers = conn
            .prepare("SELECT t_us, kind, detail FROM markers ORDER BY t_us, id")?
            .query_map([], |r| {
                Ok(Marker {
                    t_us: r.get::<_, i64>(0)? as u64,
                    kind: r.get(1)?,
                    detail: r.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let actions = conn
            .prepare("SELECT t_us, data FROM actions ORDER BY t_us, id")?
            .query_map([], |r| {
                Ok(ActionsSnapshot {
                    t_us: r.get::<_, i64>(0)? as u64,
                    data: Bytes::from(r.get::<_, Vec<u8>>(1)?),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let bookmarks = crate::bookmarks::read_all(&conn)?;

        Ok(Self {
            meta,
            frames,
            markers,
            actions,
            bookmarks,
        })
    }

    /// Receive time of the last frame, in microseconds.
    pub fn duration_us(&self) -> u64 {
        self.frames.last().map_or(0, |f| f.t_us)
    }

    /// The index of the last frame received at or before `t_us` (0 for an earlier time).
    pub fn index_at(&self, t_us: u64) -> usize {
        self.frames
            .partition_point(|f| f.t_us <= t_us)
            .saturating_sub(1)
    }
}

fn decode_chunk(raw: Bytes, out: &mut Vec<Frame>) -> Result<(), FormatError> {
    let mut at = 0usize;
    while at < raw.len() {
        if raw.len() - at < 12 {
            return Err(FormatError::Corrupt("a chunk ends inside a record header".into()));
        }
        let t_us = u64::from_le_bytes(raw[at..at + 8].try_into().expect("8 bytes"));
        let len = u32::from_le_bytes(raw[at + 8..at + 12].try_into().expect("4 bytes")) as usize;
        at += 12;
        if raw.len() - at < len {
            return Err(FormatError::Corrupt("a chunk ends inside a frame".into()));
        }
        out.push(Frame::new(t_us, raw.slice(at..at + len)));
        at += len;
    }
    Ok(())
}

/// The summary of a recording, read without decompressing frames.
#[derive(Clone, Debug, Default)]
pub struct Info {
    pub meta: Meta,
    pub frames: u64,
    pub chunks: u64,
    pub duration_us: u64,
    pub seq_first: u64,
    pub seq_last: u64,
    pub raw_bytes: u64,
    pub stored_bytes: u64,
    pub markers: BTreeMap<String, u64>,
    pub action_snapshots: u64,
    pub bookmarks: u64,
}

impl Info {
    pub fn read(path: impl AsRef<Path>) -> Result<Self, FormatError> {
        let conn = open(path.as_ref())?;
        let meta = read_meta(&conn)?;
        let (chunks, frames, duration, raw, stored): (i64, Option<i64>, Option<i64>, Option<i64>, Option<i64>) =
            conn.query_row(
                "SELECT COUNT(*), SUM(frame_count), MAX(t_end_us), SUM(raw_bytes), SUM(length(data)) FROM chunks",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )?;
        let seq_first: Option<i64> = conn
            .query_row("SELECT seq_start FROM chunks ORDER BY first_index LIMIT 1", [], |r| r.get(0))
            .ok();
        let seq_last: Option<i64> = conn
            .query_row("SELECT seq_end FROM chunks ORDER BY first_index DESC LIMIT 1", [], |r| r.get(0))
            .ok();
        let markers = conn
            .prepare("SELECT kind, COUNT(*) FROM markers GROUP BY kind")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64)))?
            .collect::<Result<BTreeMap<_, _>, _>>()?;
        let action_snapshots: i64 = conn.query_row("SELECT COUNT(*) FROM actions", [], |r| r.get(0))?;
        let bookmarks: i64 = conn.query_row("SELECT COUNT(*) FROM bookmarks", [], |r| r.get(0))?;

        Ok(Self {
            meta,
            frames: frames.unwrap_or(0) as u64,
            chunks: chunks as u64,
            duration_us: duration.unwrap_or(0) as u64,
            seq_first: seq_first.unwrap_or(0) as u64,
            seq_last: seq_last.unwrap_or(0) as u64,
            raw_bytes: raw.unwrap_or(0) as u64,
            stored_bytes: stored.unwrap_or(0) as u64,
            markers,
            action_snapshots: action_snapshots as u64,
            bookmarks: bookmarks as u64,
        })
    }
}
