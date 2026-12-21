//! Bookmarks: named points and ranges of a recording.
//!
//! A bookmark's `source` says where it came from: [`source::MANUAL`], [`source::HOTKEY`], or
//! `rule:<name>` for one an auto-bookmark rule made. Running rules again replaces the bookmarks
//! of the rules that ran, and leaves every other bookmark alone.
//!
//! Bookmarks are the one part of a recording that changes after it is written: these functions
//! open the file, change the `bookmarks` table and close it again. Frames are never touched.

use std::{path::Path, time::Duration};

use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use crate::{schema::APPLICATION_ID, FormatError};

/// Where bookmarks come from.
pub mod source {
    /// Added by hand, in the app or with `bb bookmarks add`.
    pub const MANUAL: &str = "manual";
    /// Added with the bookmark hotkey while recording.
    pub const HOTKEY: &str = "hotkey";
    /// The prefix of bookmarks made by a rule: `rule:<rule name>`.
    pub const RULE_PREFIX: &str = "rule:";

    /// The source of the bookmarks the rule `name` makes.
    pub fn rule(name: &str) -> String {
        format!("{RULE_PREFIX}{name}")
    }
}

/// A point (`t_end_us` is `None`) or a range of a recording, in receive time.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bookmark {
    /// 0 until the bookmark is stored.
    #[serde(default)]
    pub id: i64,
    pub t_start_us: u64,
    /// The end of a range; `None` for a point.
    #[serde(default)]
    pub t_end_us: Option<u64>,
    #[serde(default)]
    pub label: String,
    /// A CSS color such as `#ff7b72`; `None` for the default.
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub note: String,
    #[serde(default = "manual")]
    pub source: String,
}

fn manual() -> String {
    source::MANUAL.to_owned()
}

impl Bookmark {
    /// A point bookmark from `source`.
    pub fn point(t_us: u64, label: impl Into<String>, source: impl Into<String>) -> Self {
        Self {
            t_start_us: t_us,
            label: label.into(),
            source: source.into(),
            ..Self::default()
        }
    }

    /// A range bookmark from `source`. The ends are put in order.
    pub fn range(t_start_us: u64, t_end_us: u64, label: impl Into<String>, source: impl Into<String>) -> Self {
        Self {
            t_start_us: t_start_us.min(t_end_us),
            t_end_us: Some(t_start_us.max(t_end_us)),
            label: label.into(),
            source: source.into(),
            ..Self::default()
        }
    }

    /// "point" or "range", as stored in the `kind` column.
    pub fn kind(&self) -> &'static str {
        if self.t_end_us.is_some() {
            "range"
        } else {
            "point"
        }
    }

    /// Whether a rule made it.
    pub fn from_rule(&self) -> bool {
        self.source.starts_with(source::RULE_PREFIX)
    }
}

const COLUMNS: &str = "id, t_start_us, t_end_us, label, color, note, source";

fn from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Bookmark> {
    Ok(Bookmark {
        id: r.get(0)?,
        t_start_us: r.get::<_, i64>(1)? as u64,
        t_end_us: r.get::<_, Option<i64>>(2)?.map(|t| t as u64),
        label: r.get(3)?,
        color: r.get(4)?,
        note: r.get(5)?,
        source: r.get(6)?,
    })
}

/// Inserts `b` and returns its id.
pub(crate) fn insert(conn: &Connection, b: &Bookmark) -> Result<i64, FormatError> {
    conn.execute(
        "INSERT INTO bookmarks (kind, t_start_us, t_end_us, label, color, note, source)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            b.kind(),
            b.t_start_us as i64,
            b.t_end_us.map(|t| t as i64),
            b.label,
            b.color,
            b.note,
            b.source
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Every bookmark, by start time.
pub(crate) fn read_all(conn: &Connection) -> Result<Vec<Bookmark>, FormatError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM bookmarks ORDER BY t_start_us, id"
    ))?;
    let rows = stmt.query_map([], from_row)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

fn open_rw(path: &Path) -> Result<Connection, FormatError> {
    if !path.is_file() {
        return Err(FormatError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("{} not found", path.display()),
        )));
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    // The recorder may be writing the same file.
    conn.busy_timeout(Duration::from_secs(5))?;
    let app_id: i32 = conn.query_row("PRAGMA application_id", [], |r| r.get(0))?;
    if app_id != APPLICATION_ID {
        return Err(FormatError::NotARecording(format!(
            "{} has no .bbrec signature",
            path.display()
        )));
    }
    Ok(conn)
}

/// The bookmarks of the recording at `path`, by start time.
pub fn list(path: impl AsRef<Path>) -> Result<Vec<Bookmark>, FormatError> {
    read_all(&open_rw(path.as_ref())?)
}

/// Adds a bookmark and returns it with its id.
pub fn add(path: impl AsRef<Path>, bookmark: &Bookmark) -> Result<Bookmark, FormatError> {
    let conn = open_rw(path.as_ref())?;
    let id = insert(&conn, bookmark)?;
    Ok(Bookmark {
        id,
        ..bookmark.clone()
    })
}

/// Replaces the stored bookmark with `bookmark.id`. Fails if there is none.
pub fn update(path: impl AsRef<Path>, bookmark: &Bookmark) -> Result<(), FormatError> {
    let conn = open_rw(path.as_ref())?;
    let changed = conn.execute(
        "UPDATE bookmarks SET kind = ?2, t_start_us = ?3, t_end_us = ?4, label = ?5, color = ?6,
         note = ?7, source = ?8 WHERE id = ?1",
        params![
            bookmark.id,
            bookmark.kind(),
            bookmark.t_start_us as i64,
            bookmark.t_end_us.map(|t| t as i64),
            bookmark.label,
            bookmark.color,
            bookmark.note,
            bookmark.source
        ],
    )?;
    if changed == 0 {
        return Err(FormatError::Corrupt(format!("there is no bookmark {}", bookmark.id)));
    }
    Ok(())
}

/// Deletes the bookmark `id`. Returns whether there was one.
pub fn delete(path: impl AsRef<Path>, id: i64) -> Result<bool, FormatError> {
    let conn = open_rw(path.as_ref())?;
    Ok(conn.execute("DELETE FROM bookmarks WHERE id = ?1", params![id])? > 0)
}

/// In one transaction: deletes every bookmark a rule made, then adds `bookmarks`. Returns how
/// many were deleted. Used to run a rule file again, renamed and removed rules included.
pub fn replace_rule_bookmarks(path: impl AsRef<Path>, bookmarks: &[Bookmark]) -> Result<usize, FormatError> {
    let mut conn = open_rw(path.as_ref())?;
    let tx = conn.transaction()?;
    let deleted = tx.execute(
        "DELETE FROM bookmarks WHERE substr(source, 1, ?2) = ?1",
        params![source::RULE_PREFIX, source::RULE_PREFIX.len() as i64],
    )?;
    for b in bookmarks {
        insert(&tx, b)?;
    }
    tx.commit()?;
    Ok(deleted)
}

/// In one transaction: deletes the bookmarks whose source is one of `sources`, then adds
/// `bookmarks`. Returns how many were deleted. Used to run rules again over a recording.
pub fn replace_sources(
    path: impl AsRef<Path>,
    sources: &[String],
    bookmarks: &[Bookmark],
) -> Result<usize, FormatError> {
    let mut conn = open_rw(path.as_ref())?;
    let tx = conn.transaction()?;
    let mut deleted = 0;
    for source in sources {
        deleted += tx.execute("DELETE FROM bookmarks WHERE source = ?1", params![source])?;
    }
    for b in bookmarks {
        insert(&tx, b)?;
    }
    tx.commit()?;
    Ok(deleted)
}
