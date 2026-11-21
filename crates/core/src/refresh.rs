//! Refresh requests from readers to the indexer.
//!
//! A reader (CLI query or palette) that gets a stale answer still returns it at once, then asks
//! the indexer for a catch-up by touching a request file next to `sugu.sqlite`. The reader never
//! writes the index (baseline D1). The supervisor checks the file's mtime on its existing drive
//! poll, so a request costs the indexer no extra wakeups. Readers that want the fresher answer
//! watch [`index_mark`] and query again when it moves.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use rusqlite::Connection;

use crate::db::map_sqlite_err;
use crate::exit::Result;

pub const REQUEST_FILE: &str = "tachyon-refresh.request";
/// A reader touches the request file at most this often.
pub const MIN_REQUEST_GAP: Duration = Duration::from_secs(30);

/// The request file for the index at `db`.
pub fn request_path(db: &Path) -> PathBuf {
    db.with_file_name(REQUEST_FILE)
}

/// When the request file was last touched.
pub fn requested_at(db: &Path) -> Option<SystemTime> {
    std::fs::metadata(request_path(db))
        .and_then(|m| m.modified())
        .ok()
}

/// Touches the request file unless it was touched within [`MIN_REQUEST_GAP`]. Returns true when
/// a request was written. Failures are ignored: a missed request only means a later catch-up.
pub fn request(db: &Path) -> bool {
    let now = SystemTime::now();
    if let Some(at) = requested_at(db) {
        if now.duration_since(at).unwrap_or_default() < MIN_REQUEST_GAP {
            return false;
        }
    }
    let stamp = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    std::fs::write(request_path(db), stamp.to_string()).is_ok()
}

/// What a reader compares to see that the index moved: the newest `indexed_at` and the number
/// of volumes not `idle`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexMark {
    pub newest: i64,
    pub busy: i64,
}

impl IndexMark {
    /// True when every volume is `idle` (nothing stale, in error or indexing).
    pub fn settled(self) -> bool {
        self.busy == 0
    }
}

pub fn index_mark(conn: &Connection) -> Result<IndexMark> {
    conn.query_row(
        "SELECT COALESCE(MAX(v.indexed_at), 0), COALESCE(SUM(v.state <> 'idle'), 0)
         FROM tachyon_volumes v
         WHERE NOT EXISTS (
             SELECT 1 FROM tachyon_meta m
             WHERE m.key = 'volume.' || v.id || '.offline' AND m.value = '1'
         )",
        [],
        |r| {
            Ok(IndexMark {
                newest: r.get(0)?,
                busy: r.get(1)?,
            })
        },
    )
    .map_err(map_sqlite_err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{open_writer, upsert_volume};

    fn tmp(label: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("tachyon-refresh-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_request_is_written_once_per_gap() {
        let d = tmp("gap");
        let db = d.join("sugu.sqlite");
        assert!(requested_at(&db).is_none());
        assert!(request(&db));
        assert!(requested_at(&db).is_some());
        assert!(!request(&db), "second request inside the gap is dropped");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_mark_moves_with_indexed_at_and_state() {
        let d = tmp("mark");
        let conn = open_writer(&d.join("sugu.sqlite"), 2000).unwrap();
        let empty = index_mark(&conn).unwrap();
        assert_eq!(empty, IndexMark { newest: 0, busy: 0 });
        let v = upsert_volume(&conn, r"E:\", Some(1), "walk", None, Some(1), "stale").unwrap();
        let stale = index_mark(&conn).unwrap();
        assert!(!stale.settled());
        conn.execute(
            "UPDATE tachyon_volumes SET state = 'idle', indexed_at = 9 WHERE id = ?1",
            [v],
        )
        .unwrap();
        let after = index_mark(&conn).unwrap();
        assert!(after.settled());
        assert_ne!(after, stale);
        let off = upsert_volume(&conn, r"F:\", Some(2), "walk", None, Some(1), "stale").unwrap();
        crate::db::set_meta(&conn, &format!("volume.{off}.offline"), "1").unwrap();
        assert!(
            index_mark(&conn).unwrap().settled(),
            "offline stale volume does not keep index_mark busy"
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}
