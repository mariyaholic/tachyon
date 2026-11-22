//! `tachyon-ui.sqlite`: launch counts, query history and pins (F02, F15; baseline D1).
//!
//! The palette process is the only writer. `sugu.sqlite` keeps its single writer (`tachyon-idx`).
//! Losing this file loses ranking memory only.
//!
//! ```sql
//! -- user_version = 1
//! CREATE TABLE launches (path_key TEXT PRIMARY KEY, path TEXT NOT NULL,
//!                        count INTEGER NOT NULL, last_at INTEGER NOT NULL) WITHOUT ROWID;
//! CREATE TABLE history  (id INTEGER PRIMARY KEY, query TEXT NOT NULL, at INTEGER NOT NULL);
//! CREATE TABLE pins     (query_key TEXT NOT NULL, path_key TEXT NOT NULL, path TEXT NOT NULL,
//!                        at INTEGER NOT NULL, PRIMARY KEY (query_key, path_key)) WITHOUT ROWID;
//! CREATE TABLE ui_update_state (id INTEGER PRIMARY KEY CHECK (id = 1), last_checked_at INTEGER,
//!                               latest_version TEXT, release_url TEXT, dismissed_version TEXT,
//!                               backoff_until INTEGER);
//! ```

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use rusqlite::{params, Connection};

use crate::db::map_sqlite_err;
use crate::exit::{Error, Result};
use crate::fold;
use crate::rank::frecency;
use crate::update::UpdateState;

pub const UI_DB_FILE: &str = "tachyon-ui.sqlite";
pub const HISTORY_KEEP: usize = 200;
/// Launch rows offered to the query engine as extra candidates.
pub const LAUNCH_CANDIDATES: usize = 200;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS launches (
  path_key TEXT PRIMARY KEY, path TEXT NOT NULL,
  count INTEGER NOT NULL, last_at INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS history (
  id INTEGER PRIMARY KEY, query TEXT NOT NULL, at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS pins (
  query_key TEXT NOT NULL, path_key TEXT NOT NULL, path TEXT NOT NULL,
  at INTEGER NOT NULL, PRIMARY KEY (query_key, path_key)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS ui_update_state (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  last_checked_at INTEGER,
  latest_version TEXT,
  release_url TEXT,
  dismissed_version TEXT,
  backoff_until INTEGER);
";

/// Folded, trimmed query text. Pins and history de-duplication use it.
pub fn query_key(raw: &str) -> String {
    fold::key(raw.trim())
}

pub struct UiLedger {
    conn: Connection,
}

impl UiLedger {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|source| Error::Io {
                    context: "create ui ledger directory",
                    source,
                })?;
            }
        }
        let conn = Connection::open(path).map_err(map_sqlite_err)?;
        conn.busy_timeout(Duration::from_millis(2_000))
            .map_err(map_sqlite_err)?;
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")
            .map_err(map_sqlite_err)?;
        Self::init(conn)
    }

    pub fn open_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory().map_err(map_sqlite_err)?)
    }

    fn init(conn: Connection) -> Result<Self> {
        fold::register(&conn).map_err(map_sqlite_err)?;
        conn.execute_batch(SCHEMA).map_err(map_sqlite_err)?;
        conn.execute_batch("PRAGMA user_version = 1;")
            .map_err(map_sqlite_err)?;
        Ok(Self { conn })
    }

    /// Records one launch of `path` (F02).
    pub fn record_launch(&self, path: &str, now: i64) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO launches (path_key, path, count, last_at) VALUES (?1, ?2, 1, ?3)
                 ON CONFLICT(path_key) DO UPDATE SET
                   count = count + 1, last_at = excluded.last_at, path = excluded.path",
                params![fold::path_key(path), path, now],
            )
            .map_err(map_sqlite_err)?;
        Ok(())
    }

    /// Frecency by path key for every recorded launch.
    pub fn frecency_map(&self, now: i64) -> Result<HashMap<String, f64>> {
        let mut stmt = self
            .conn
            .prepare("SELECT path_key, count, last_at FROM launches")
            .map_err(map_sqlite_err)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })
            .map_err(map_sqlite_err)?;
        let mut out = HashMap::new();
        for row in rows {
            let (key, count, last_at) = row.map_err(map_sqlite_err)?;
            out.insert(key, frecency(count, last_at, now));
        }
        Ok(out)
    }

    /// Most recently launched paths, as candidates the index may not hold.
    pub fn recent_launch_paths(&self, limit: usize) -> Result<Vec<String>> {
        self.paths(
            "SELECT path FROM launches ORDER BY last_at DESC LIMIT ?1",
            params![limit as i64],
        )
    }

    /// Records a submitted query. History keeps the last 200 distinct queries.
    pub fn record_query(&self, raw: &str, now: i64) -> Result<()> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        self.conn
            .execute(
                "DELETE FROM history WHERE tachyon_fold(query) = ?1",
                [query_key(trimmed)],
            )
            .map_err(map_sqlite_err)?;
        self.conn
            .execute(
                "INSERT INTO history (query, at) VALUES (?1, ?2)",
                params![trimmed, now],
            )
            .map_err(map_sqlite_err)?;
        self.conn
            .execute(
                "DELETE FROM history WHERE id NOT IN
                 (SELECT id FROM history ORDER BY id DESC LIMIT ?1)",
                [HISTORY_KEEP as i64],
            )
            .map_err(map_sqlite_err)?;
        Ok(())
    }

    /// Queries, newest first.
    pub fn history(&self, limit: usize) -> Result<Vec<String>> {
        self.paths(
            "SELECT query FROM history ORDER BY id DESC LIMIT ?1",
            params![limit as i64],
        )
    }

    /// Pins `path` for `query` or removes the pin. Returns whether it is pinned afterwards.
    pub fn toggle_pin(&self, raw_query: &str, path: &str, now: i64) -> Result<bool> {
        let (qk, pk) = (query_key(raw_query), fold::path_key(path));
        let removed = self
            .conn
            .execute(
                "DELETE FROM pins WHERE query_key = ?1 AND path_key = ?2",
                params![qk, pk],
            )
            .map_err(map_sqlite_err)?;
        if removed > 0 {
            return Ok(false);
        }
        self.conn
            .execute(
                "INSERT INTO pins (query_key, path_key, path, at) VALUES (?1, ?2, ?3, ?4)",
                params![qk, pk, path, now],
            )
            .map_err(map_sqlite_err)?;
        Ok(true)
    }

    /// Path keys pinned for `raw_query`.
    pub fn pin_keys(&self, raw_query: &str) -> Result<HashSet<String>> {
        Ok(self
            .paths(
                "SELECT path_key FROM pins WHERE query_key = ?1",
                params![query_key(raw_query)],
            )?
            .into_iter()
            .collect())
    }

    /// Pinned paths for `raw_query`, newest pin first.
    pub fn pinned_paths(&self, raw_query: &str) -> Result<Vec<String>> {
        self.paths(
            "SELECT path FROM pins WHERE query_key = ?1 ORDER BY at DESC",
            params![query_key(raw_query)],
        )
    }

    /// Removes launch and pin rows for paths that no longer exist. The palette calls this for the
    /// ledger-sourced rows it is about to show.
    pub fn forget_paths(&self, paths: &[String]) -> Result<()> {
        for p in paths {
            let key = fold::path_key(p);
            self.conn
                .execute("DELETE FROM launches WHERE path_key = ?1", [&key])
                .map_err(map_sqlite_err)?;
            self.conn
                .execute("DELETE FROM pins WHERE path_key = ?1", [&key])
                .map_err(map_sqlite_err)?;
        }
        Ok(())
    }

    fn paths<P: rusqlite::Params>(&self, sql: &str, p: P) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(sql).map_err(map_sqlite_err)?;
        let rows = stmt
            .query_map(p, |r| r.get::<_, String>(0))
            .map_err(map_sqlite_err)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(map_sqlite_err)?);
        }
        Ok(out)
    }

    pub fn user_version(&self) -> Result<i64> {
        self.conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(map_sqlite_err)
    }

    pub fn read_update_state(&self) -> Result<UpdateState> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT last_checked_at, latest_version, release_url, dismissed_version, backoff_until
                 FROM ui_update_state WHERE id = 1",
            )
            .map_err(map_sqlite_err)?;
        let mut rows = stmt.query([]).map_err(map_sqlite_err)?;
        match rows.next().map_err(map_sqlite_err)? {
            Some(r) => Ok(UpdateState {
                last_checked_at: r.get(0).map_err(map_sqlite_err)?,
                latest_version: r.get(1).map_err(map_sqlite_err)?,
                release_url: r.get(2).map_err(map_sqlite_err)?,
                dismissed_version: r.get(3).map_err(map_sqlite_err)?,
                backoff_until: r.get(4).map_err(map_sqlite_err)?,
            }),
            None => Ok(UpdateState::default()),
        }
    }

    pub fn record_update_check_success(
        &self,
        now: i64,
        latest_version: &str,
        release_url: &str,
    ) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO ui_update_state (id, last_checked_at, latest_version, release_url, backoff_until)
                 VALUES (1, ?1, ?2, ?3, NULL)
                 ON CONFLICT(id) DO UPDATE SET
                   last_checked_at = excluded.last_checked_at,
                   latest_version = excluded.latest_version,
                   release_url = excluded.release_url,
                   backoff_until = NULL",
                params![now, latest_version, release_url],
            )
            .map_err(map_sqlite_err)?;
        Ok(())
    }

    pub fn record_update_check_error(&self, now: i64, backoff_secs: i64) -> Result<()> {
        let backoff_until = now.saturating_add(backoff_secs);
        self.conn
            .execute(
                "INSERT INTO ui_update_state (id, backoff_until)
                 VALUES (1, ?1)
                 ON CONFLICT(id) DO UPDATE SET
                   backoff_until = excluded.backoff_until",
                params![backoff_until],
            )
            .map_err(map_sqlite_err)?;
        Ok(())
    }

    pub fn dismiss_update_version(&self, version: &str) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO ui_update_state (id, dismissed_version)
                 VALUES (1, ?1)
                 ON CONFLICT(id) DO UPDATE SET
                   dismissed_version = excluded.dismissed_version",
                params![version],
            )
            .map_err(map_sqlite_err)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_version_and_idempotent_open() {
        let dir = std::env::temp_dir().join(format!("tachyon-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(UI_DB_FILE);
        let l = UiLedger::open(&path).unwrap();
        assert_eq!(l.user_version().unwrap(), 1);
        l.record_launch(r"C:\a.txt", 10).unwrap();
        drop(l);
        let l = UiLedger::open(&path).unwrap();
        assert_eq!(l.frecency_map(10).unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn launches_accumulate_and_decay() {
        let l = UiLedger::open_memory().unwrap();
        let day = 86_400;
        l.record_launch(r"C:\Docs\A.txt", 0).unwrap();
        l.record_launch(r"c:\docs\a.TXT", 0).unwrap();
        l.record_launch(r"C:\b.txt", 0).unwrap();
        let m = l.frecency_map(14 * day).unwrap();
        assert!((m[&fold::path_key(r"C:\docs\a.txt")] - 1.0).abs() < 1e-9);
        assert!((m[&fold::path_key(r"C:\b.txt")] - 0.5).abs() < 1e-9);
        assert_eq!(l.recent_launch_paths(1).unwrap().len(), 1);
    }

    #[test]
    fn history_dedupes_and_keeps_200() {
        let l = UiLedger::open_memory().unwrap();
        l.record_query("Report", 1).unwrap();
        l.record_query("other", 2).unwrap();
        l.record_query("  report ", 3).unwrap();
        l.record_query("   ", 4).unwrap();
        assert_eq!(l.history(10).unwrap(), vec!["report", "other"]);
        for i in 0..250 {
            l.record_query(&format!("q{i}"), 10 + i).unwrap();
        }
        let h = l.history(1_000).unwrap();
        assert_eq!(h.len(), HISTORY_KEEP);
        assert_eq!(h[0], "q249");
    }

    #[test]
    fn pins_toggle_per_query_key() {
        let l = UiLedger::open_memory().unwrap();
        assert!(l.toggle_pin("Notes", r"C:\a\notes.txt", 1).unwrap());
        assert!(l
            .pin_keys(" notes ")
            .unwrap()
            .contains(&fold::path_key(r"C:\A\NOTES.txt")));
        assert!(l.pin_keys("other").unwrap().is_empty());
        assert_eq!(l.pinned_paths("notes").unwrap(), vec![r"C:\a\notes.txt"]);
        assert!(!l.toggle_pin("notes", r"c:\a\notes.txt", 2).unwrap());
        assert!(l.pin_keys("notes").unwrap().is_empty());
    }

    #[test]
    fn forget_removes_launches_and_pins() {
        let l = UiLedger::open_memory().unwrap();
        l.record_launch(r"C:\gone.txt", 1).unwrap();
        l.toggle_pin("g", r"C:\gone.txt", 1).unwrap();
        l.forget_paths(&[r"C:\GONE.txt".to_string()]).unwrap();
        assert!(l.frecency_map(1).unwrap().is_empty());
        assert!(l.pin_keys("g").unwrap().is_empty());
    }

    #[test]
    fn update_state_round_trip() {
        use crate::update::{DAILY_ERROR_BACKOFF_SECS, ERROR_BACKOFF_SECS};

        let l = UiLedger::open_memory().unwrap();
        assert_eq!(l.read_update_state().unwrap(), UpdateState::default());

        for backoff in [ERROR_BACKOFF_SECS, DAILY_ERROR_BACKOFF_SECS] {
            l.record_update_check_error(1000, backoff).unwrap();
            let st = l.read_update_state().unwrap();
            assert_eq!(st.backoff_until, Some(1000 + backoff));
            assert_eq!(st.last_checked_at, None);
        }

        l.record_update_check_success(
            2000,
            "0.2.0",
            "https://github.com/mariyaholic/tachyon/releases/tag/v0.2.0",
        )
        .unwrap();
        let st = l.read_update_state().unwrap();
        assert_eq!(st.last_checked_at, Some(2000));
        assert_eq!(st.latest_version.as_deref(), Some("0.2.0"));
        assert_eq!(st.backoff_until, None);

        l.dismiss_update_version("0.2.0").unwrap();
        let st = l.read_update_state().unwrap();
        assert_eq!(st.dismissed_version.as_deref(), Some("0.2.0"));
        assert_eq!(st.latest_version.as_deref(), Some("0.2.0"));
    }
}
