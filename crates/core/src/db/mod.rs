//! Writer and read-only SQLite connection constructors plus ledger maintenance.

pub mod migrations;

use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use std::path::Path;
use std::time::Duration;

use crate::exit::{Error, Result};
use crate::paths::{join_child_path, FrnCache};
use migrations::{ensure_fts5_enabled, migrate_0001};

pub const DEFAULT_EVENT_KEEP: usize = 2_000;
pub const FREELIST_VACUUM_THRESHOLD_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct VolumeRow {
    pub id: i64,
    pub mount: String,
    pub serial: Option<i64>,
    pub mode: String,
    pub journal_id: Option<i64>,
    pub next_usn: i64,
    pub root_frn: Option<i64>,
    pub indexed_at: Option<i64>,
    pub state: String,
}

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub volume_id: i64,
    pub frn: i64,
    pub parent_frn: i64,
    pub name: String,
    pub depth: i64,
    pub kind: String,
    pub size: Option<i64>,
    pub mtime: Option<i64>,
    pub attrs: i64,
}

/// Opens `sugu.sqlite` as the sole writer (`tachyon-idx` / `tachyon index`),
/// verifying FTS5 support and running migration 0001 inside `BEGIN IMMEDIATE`.
pub fn open_writer(db_path: &Path, busy_timeout_ms: u64) -> Result<Connection> {
    if let Some(parent) = db_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|source| Error::Io {
                context: "create sugu database directory",
                source,
            })?;
        }
    }

    let is_new = !db_path.exists();
    let mut conn = Connection::open(db_path).map_err(map_sqlite_err)?;
    conn.busy_timeout(Duration::from_millis(busy_timeout_ms))
        .map_err(map_sqlite_err)?;
    // `BEGIN IMMEDIATE` waits on the busy handler. A deferred transaction that reads first and
    // writes later fails at once with Busy when another connection committed in between.
    conn.set_transaction_behavior(rusqlite::TransactionBehavior::Immediate);

    ensure_fts5_enabled(&conn)?;
    crate::fold::register(&conn).map_err(map_sqlite_err)?;
    if is_new {
        conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL;")
            .map_err(map_sqlite_err)?;
    }
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA cache_size = -2048;
         PRAGMA foreign_keys = ON;",
    )
    .map_err(map_sqlite_err)?;

    migrate_0001(&conn)?;
    Ok(conn)
}

/// Opens `sugu.sqlite` strictly read-only (`SQLITE_OPEN_READ_ONLY` + `PRAGMA query_only = 1`)
/// for the palette and query commands so the UI process can never write the ledger.
pub fn open_readonly(db_path: &Path, busy_timeout_ms: u64) -> Result<Connection> {
    if !db_path.exists() {
        return Err(Error::NotFound(format!(
            "index database does not exist yet at {}",
            db_path.display()
        )));
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db_path, flags).map_err(map_sqlite_err)?;
    conn.busy_timeout(Duration::from_millis(busy_timeout_ms))
        .map_err(map_sqlite_err)?;
    ensure_fts5_enabled(&conn)?;
    crate::fold::register(&conn).map_err(map_sqlite_err)?;
    conn.execute_batch(
        "PRAGMA query_only = 1;
         PRAGMA cache_size = -2048;",
    )
    .map_err(map_sqlite_err)?;
    Ok(conn)
}

pub fn upsert_volume(
    conn: &Connection,
    mount: &str,
    serial: Option<i64>,
    mode: &str,
    journal_id: Option<i64>,
    root_frn: Option<i64>,
    state: &str,
) -> Result<i64> {
    conn.execute(
        "INSERT INTO tachyon_volumes (mount, serial, mode, journal_id, next_usn, root_frn, state)
         VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6)
         ON CONFLICT(mount) DO UPDATE SET
           serial = COALESCE(excluded.serial, tachyon_volumes.serial),
           mode = excluded.mode,
           journal_id = COALESCE(excluded.journal_id, tachyon_volumes.journal_id),
           root_frn = COALESCE(excluded.root_frn, tachyon_volumes.root_frn),
           state = excluded.state",
        params![mount, serial, mode, journal_id, root_frn, state],
    )
    .map_err(map_sqlite_err)?;

    let id: i64 = conn
        .query_row(
            "SELECT id FROM tachyon_volumes WHERE mount = ?1",
            [mount],
            |r| r.get(0),
        )
        .map_err(map_sqlite_err)?;
    Ok(id)
}

pub fn get_volume(conn: &Connection, volume_id: i64) -> Result<Option<VolumeRow>> {
    conn.query_row(
        "SELECT id, mount, serial, mode, journal_id, next_usn, root_frn, indexed_at, state
         FROM tachyon_volumes WHERE id = ?1",
        [volume_id],
        row_to_volume,
    )
    .optional()
    .map_err(map_sqlite_err)
}

pub fn list_volumes(conn: &Connection) -> Result<Vec<VolumeRow>> {
    let mut stmt = conn
        .prepare(
            "SELECT id, mount, serial, mode, journal_id, next_usn, root_frn, indexed_at, state
             FROM tachyon_volumes ORDER BY id ASC",
        )
        .map_err(map_sqlite_err)?;
    let rows = stmt.query_map([], row_to_volume).map_err(map_sqlite_err)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(map_sqlite_err)?);
    }
    Ok(out)
}

fn row_to_volume(r: &rusqlite::Row<'_>) -> rusqlite::Result<VolumeRow> {
    Ok(VolumeRow {
        id: r.get(0)?,
        mount: r.get(1)?,
        serial: r.get(2)?,
        mode: r.get(3)?,
        journal_id: r.get(4)?,
        next_usn: r.get(5)?,
        root_frn: r.get(6)?,
        indexed_at: r.get(7)?,
        state: r.get(8)?,
    })
}

pub fn record_event(
    conn: &Connection,
    at: i64,
    volume_id: Option<i64>,
    kind: &str,
    detail: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO tachyon_events (at, volume_id, kind, detail) VALUES (?1, ?2, ?3, ?4)",
        params![at, volume_id, kind, detail],
    )
    .map_err(map_sqlite_err)?;
    trim_events(conn, DEFAULT_EVENT_KEEP)?;
    Ok(())
}

pub fn trim_events(conn: &Connection, keep: usize) -> Result<usize> {
    let deleted = conn
        .execute(
            "DELETE FROM tachyon_events
             WHERE id NOT IN (
               SELECT id FROM tachyon_events ORDER BY at DESC, id DESC LIMIT ?1
             )",
            [keep as i64],
        )
        .map_err(map_sqlite_err)?;
    Ok(deleted)
}

pub fn maybe_incremental_vacuum(conn: &Connection, threshold_bytes: u64) -> Result<bool> {
    let page_size: i64 = conn
        .query_row("PRAGMA page_size", [], |r| r.get(0))
        .map_err(map_sqlite_err)?;
    let freelist_count: i64 = conn
        .query_row("PRAGMA freelist_count", [], |r| r.get(0))
        .map_err(map_sqlite_err)?;
    let free_bytes = (page_size.max(0) as u64).saturating_mul(freelist_count.max(0) as u64);
    if free_bytes > threshold_bytes {
        conn.execute_batch("PRAGMA incremental_vacuum;")
            .map_err(map_sqlite_err)?;
        return Ok(true);
    }
    Ok(false)
}

/// Reconstructs the full Windows path of `(volume_id, frn)` by walking `parent_frn` links
/// up to `root_frn`, memoizing intermediate nodes inside `cache`.
pub fn resolve_frn_path(
    conn: &Connection,
    cache: &mut FrnCache,
    volume_id: i64,
    frn: i64,
    mount: &str,
    root_frn: Option<i64>,
) -> Result<String> {
    if let Some(hit) = cache.get(volume_id, frn) {
        return Ok(hit.to_string());
    }

    let mut chain: Vec<(i64, String)> = Vec::new();
    let mut cur = frn;
    let mut base_prefix = mount.to_string();

    for _ in 0..128 {
        if root_frn == Some(cur) {
            base_prefix = mount.to_string();
            break;
        }
        if let Some(cached) = cache.get(volume_id, cur) {
            base_prefix = cached.to_string();
            break;
        }
        let row: Option<(i64, String)> = conn
            .query_row(
                "SELECT parent_frn, name FROM tachyon_files WHERE volume_id = ?1 AND frn = ?2",
                params![volume_id, cur],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(map_sqlite_err)?;
        let Some((parent_frn, name)) = row else {
            break;
        };
        chain.push((cur, name));
        if parent_frn == cur || root_frn == Some(parent_frn) {
            base_prefix = mount.to_string();
            break;
        }
        cur = parent_frn;
    }

    let mut built = base_prefix;
    for (node_frn, name) in chain.into_iter().rev() {
        built = join_child_path(&built, &name);
        cache.insert(volume_id, node_frn, built.clone());
    }
    Ok(built)
}

pub fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO tachyon_meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )
    .map_err(map_sqlite_err)?;
    Ok(())
}

pub fn get_meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    conn.query_row(
        "SELECT value FROM tachyon_meta WHERE key = ?1",
        [key],
        |r| r.get(0),
    )
    .optional()
    .map_err(map_sqlite_err)
}

pub fn map_sqlite_err(err: rusqlite::Error) -> Error {
    if matches!(
        err,
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked,
                ..
            },
            _
        )
    ) {
        return Error::Busy(format!(
            "database write lock held by another process: {err}"
        ));
    }
    Error::Db(err)
}

/// `tachyon_meta` key that records the FTS rowid form. `key1` means every `tachyon_fts` row has
/// the rowid [`fts_rowid`] gives, so per-row deletes and lookups use the rowid instead of
/// scanning the unindexed `volume_id` and `frn` columns. `tachyon-idx` sets it after
/// `migrate::ensure_fts_keyed`. No schema change (baseline D2).
pub const FTS_ROWID_FORM_KEY: &str = "fts_rowid_form";
pub const FTS_ROWID_FORM: &str = "key1";

/// Low bits of a USN FTS rowid: the 48-bit MFT record index of the FRN. The upper 16 bits of an
/// FRN are the reuse sequence; one live file holds a given index at a time.
const FRN_INDEX_MASK: i64 = 0xFFFF_FFFF_FFFF;

/// FTS rowid of a row on a USN volume: the volume id in bits 48-62, the MFT index below it.
/// Always positive for volume ids below 32,768.
pub fn usn_fts_rowid(volume_id: i64, frn: i64) -> i64 {
    (volume_id << 48) | (frn & FRN_INDEX_MASK)
}

/// FTS rowid of a row on a walk volume. Walk ids are positive hashes, so these are negative and
/// never meet a USN rowid.
pub fn walk_fts_rowid(frn: i64) -> i64 {
    -frn
}

/// The FTS rowid for a row, by the volume's mode (`walk` or `usn`).
pub fn fts_rowid(walk: bool, volume_id: i64, frn: i64) -> i64 {
    if walk {
        walk_fts_rowid(frn)
    } else {
        usn_fts_rowid(volume_id, frn)
    }
}

/// True once `tachyon_meta` records the keyed rowid form.
pub fn fts_rows_keyed(conn: &Connection) -> Result<bool> {
    Ok(get_meta(conn, FTS_ROWID_FORM_KEY)?.as_deref() == Some(FTS_ROWID_FORM))
}

/// Indexed path of one row. Tries both rowid forms first and falls back to a scan, so it also
/// works on a database the indexer has not converted yet.
pub fn fts_path(conn: &Connection, volume_id: i64, frn: i64) -> Result<Option<String>> {
    let keyed: Option<String> = conn
        .query_row(
            "SELECT path FROM tachyon_fts WHERE rowid IN (?1, ?2) AND volume_id = ?3 AND frn = ?4",
            rusqlite::params![
                usn_fts_rowid(volume_id, frn),
                walk_fts_rowid(frn),
                volume_id,
                frn
            ],
            |r| r.get(0),
        )
        .optional()
        .map_err(map_sqlite_err)?;
    if keyed.is_some() || fts_rows_keyed(conn)? {
        return Ok(keyed);
    }
    conn.query_row(
        "SELECT path FROM tachyon_fts WHERE volume_id = ?1 AND frn = ?2 LIMIT 1",
        rusqlite::params![volume_id, frn],
        |r| r.get(0),
    )
    .optional()
    .map_err(map_sqlite_err)
}

/// Replaces the FTS row of a USN-volume entry: a rowid delete and a keyed insert.
pub fn put_usn_fts(
    conn: &Connection,
    volume_id: i64,
    frn: i64,
    name: &str,
    path: &str,
) -> Result<()> {
    let rowid = usn_fts_rowid(volume_id, frn);
    conn.prepare_cached("DELETE FROM tachyon_fts WHERE rowid = ?1")
        .and_then(|mut s| s.execute([rowid]))
        .map_err(map_sqlite_err)?;
    conn.prepare_cached(
        "INSERT INTO tachyon_fts (rowid, name, path, volume_id, frn) VALUES (?1, ?2, ?3, ?4, ?5)",
    )
    .and_then(|mut s| s.execute(rusqlite::params![rowid, name, path, volume_id, frn]))
    .map_err(map_sqlite_err)?;
    Ok(())
}

/// Deletes the FTS row of a USN-volume entry by rowid.
pub fn delete_usn_fts(conn: &Connection, volume_id: i64, frn: i64) -> Result<()> {
    conn.prepare_cached("DELETE FROM tachyon_fts WHERE rowid = ?1")
        .and_then(|mut s| s.execute([usn_fts_rowid(volume_id, frn)]))
        .map_err(map_sqlite_err)?;
    Ok(())
}

/// Removes every `tachyon_files` and `tachyon_fts` row of one volume. Call it inside the
/// caller's transaction.
///
/// An FTS5 delete has to tokenize the stored name again to remove its index entries, so a
/// row-by-row delete of a million-name volume takes minutes, holds the write lock for all of
/// them and writes a WAL as large as the index. When no other volume has rows, the table is
/// dropped and created again from its stored definition instead, which takes milliseconds. A
/// USN volume that shares the table deletes its keyed rowid range; a walk volume (hashed rowids)
/// falls back to the column scan.
pub fn wipe_volume_rows(conn: &Connection, volume_id: i64) -> Result<()> {
    let other: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM tachyon_files WHERE volume_id < ?1)
                 OR EXISTS(SELECT 1 FROM tachyon_files WHERE volume_id > ?1)",
            [volume_id],
            |r| r.get(0),
        )
        .map_err(map_sqlite_err)?;
    if !other {
        let sql: Option<String> = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'tachyon_fts'",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_sqlite_err)?;
        if let Some(sql) = sql {
            conn.execute_batch("DROP TABLE tachyon_fts;")
                .map_err(map_sqlite_err)?;
            conn.execute_batch(&sql).map_err(map_sqlite_err)?;
        }
    } else {
        let walk: bool = conn
            .query_row(
                "SELECT mode = 'walk' FROM tachyon_volumes WHERE id = ?1",
                [volume_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_sqlite_err)?
            .unwrap_or(false);
        if walk || !fts_rows_keyed(conn)? {
            conn.execute("DELETE FROM tachyon_fts WHERE volume_id = ?1", [volume_id])
                .map_err(map_sqlite_err)?;
        } else {
            let lo = usn_fts_rowid(volume_id, 0);
            conn.execute(
                "DELETE FROM tachyon_fts WHERE rowid BETWEEN ?1 AND ?2",
                params![lo, lo | FRN_INDEX_MASK],
            )
            .map_err(map_sqlite_err)?;
        }
    }
    conn.execute(
        "DELETE FROM tachyon_files WHERE volume_id = ?1",
        [volume_id],
    )
    .map_err(map_sqlite_err)?;
    Ok(())
}

/// `tachyon_meta` key the running indexer refreshes with the current Unix time, whether it runs
/// as the service or in a console (`tachyon-idx run`). `0` means it stopped cleanly.
pub const HEARTBEAT_KEY: &str = "indexer.heartbeat";
/// How often the indexer refreshes [`HEARTBEAT_KEY`].
pub const HEARTBEAT_EVERY: Duration = Duration::from_secs(30);
/// A heartbeat older than this means no indexer is running.
pub const HEARTBEAT_FRESH: Duration = Duration::from_secs(90);

pub fn write_heartbeat(conn: &Connection, now: i64) -> Result<()> {
    set_meta(conn, HEARTBEAT_KEY, &now.to_string())
}

/// True when an indexer refreshed its heartbeat within [`HEARTBEAT_FRESH`] of `now`.
pub fn indexer_alive(conn: &Connection, now: i64) -> Result<bool> {
    let at = get_meta(conn, HEARTBEAT_KEY)?
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0);
    Ok(at > 0 && now - at <= HEARTBEAT_FRESH.as_secs() as i64 && at <= now + 60)
}

/// Detail of the newest `error` event, if any.
pub fn last_error(conn: &Connection) -> Result<Option<(i64, String)>> {
    conn.query_row(
        "SELECT at, detail FROM tachyon_events WHERE kind = 'error' ORDER BY at DESC, id DESC LIMIT 1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
    .map_err(map_sqlite_err)
}

#[cfg(test)]
mod wipe_tests {
    use super::*;

    fn db(label: &str) -> Connection {
        let d = std::env::temp_dir().join(format!("tachyon-wipe-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        open_writer(&d.join("sugu.sqlite"), 2000).unwrap()
    }

    fn put(conn: &Connection, vol: i64, frn: i64, name: &str) {
        conn.execute(
            "INSERT INTO tachyon_files VALUES (?1, ?2, 5, ?3, 1, 'file', NULL, NULL, 0)",
            params![vol, frn, name],
        )
        .unwrap();
        put_usn_fts(conn, vol, frn, name, &format!(r"C:\{name}")).unwrap();
    }

    fn fts_hits(conn: &Connection, q: &str) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM tachyon_fts WHERE tachyon_fts MATCH ?1",
            [q],
            |r| r.get(0),
        )
        .unwrap()
    }

    #[test]
    fn wiping_the_only_volume_leaves_a_working_empty_table() {
        let c = db("only");
        set_meta(&c, FTS_ROWID_FORM_KEY, FTS_ROWID_FORM).unwrap();
        let v = upsert_volume(&c, r"C:\", None, "usn", Some(1), Some(5), "idle").unwrap();
        put(&c, v, 100, "report.txt");
        wipe_volume_rows(&c, v).unwrap();
        assert_eq!(fts_hits(&c, "report"), 0);
        put(&c, v, 101, "report-two.txt");
        assert_eq!(
            fts_hits(&c, "port"),
            1,
            "trigram table recreated with its tokenizer"
        );
    }

    #[test]
    fn wiping_one_volume_keeps_the_other() {
        let c = db("two");
        set_meta(&c, FTS_ROWID_FORM_KEY, FTS_ROWID_FORM).unwrap();
        let a = upsert_volume(&c, r"C:\", None, "usn", Some(1), Some(5), "idle").unwrap();
        let b = upsert_volume(&c, r"D:\", None, "usn", Some(2), Some(5), "idle").unwrap();
        put(&c, a, 100, "alpha.txt");
        put(&c, b, 100, "beta.txt");
        wipe_volume_rows(&c, a).unwrap();
        assert_eq!(fts_hits(&c, "alpha"), 0);
        assert_eq!(fts_hits(&c, "beta"), 1);
        let left: i64 = c
            .query_row("SELECT COUNT(*) FROM tachyon_files", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 1);
    }

    #[test]
    fn heartbeat_is_fresh_for_90_seconds_and_zero_means_stopped() {
        let c = db("beat");
        assert!(!indexer_alive(&c, 1_000).unwrap());
        write_heartbeat(&c, 1_000).unwrap();
        assert!(indexer_alive(&c, 1_060).unwrap());
        assert!(!indexer_alive(&c, 1_091).unwrap());
        write_heartbeat(&c, 0).unwrap();
        assert!(!indexer_alive(&c, 1).unwrap());
    }
}
