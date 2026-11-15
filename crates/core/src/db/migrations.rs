//! SQLite schema migration 0001 for `sugu.sqlite`.
//!
//! Shared suite rules:
//! - Tachyon owns migration 0001 (`tachyon_*` tables + trigram FTS5).
//! - Clipbase follows in 0002 (`clipbase_*` tables).
//! - Tachyon knows versions up to `KNOWN_MAX_VERSION = 2`; never lowers `user_version`;
//!   refuses > 2 with exit 4 (`ledger.newer`); runs inside `BEGIN IMMEDIATE` under busy timeout.

use rusqlite::{Connection, OptionalExtension};

use crate::db::map_sqlite_err;
use crate::exit::{Error, Result};

pub const KNOWN_MAX_VERSION: i64 = 2;
const MIGRATION_0001: &str = include_str!("../../migrations/0001.sql");

pub fn ensure_fts5_enabled(conn: &Connection) -> Result<()> {
    let enabled: i64 = conn
        .query_row("SELECT sqlite_compileoption_used('ENABLE_FTS5')", [], |r| {
            r.get(0)
        })
        .map_err(map_sqlite_err)?;
    if enabled != 1 {
        return Err(Error::Unsupported(
            "bundled SQLite does not have ENABLE_FTS5 compiled in".to_string(),
        ));
    }
    Ok(())
}

pub fn migrate_0001(conn: &Connection) -> Result<i64> {
    conn.execute_batch("BEGIN IMMEDIATE;")
        .map_err(map_sqlite_err)?;

    let result = apply_migration_locked(conn);
    match result {
        Ok(ver) => {
            conn.execute_batch("COMMIT;").map_err(map_sqlite_err)?;
            Ok(ver)
        }
        Err(err) => {
            let _ = conn.execute_batch("ROLLBACK;");
            Err(err)
        }
    }
}

fn apply_migration_locked(conn: &Connection) -> Result<i64> {
    let user_ver: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(map_sqlite_err)?;

    let has_meta: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='meta')",
            [],
            |r| r.get(0),
        )
        .map_err(map_sqlite_err)?;

    let meta_ver: i64 = if has_meta {
        conn.query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |r| {
                let s: String = r.get(0)?;
                Ok(s.trim().parse::<i64>().unwrap_or(0))
            },
        )
        .optional()
        .map_err(map_sqlite_err)?
        .unwrap_or(0)
    } else {
        0
    };

    let current = user_ver.max(meta_ver);
    if current > KNOWN_MAX_VERSION {
        return Err(Error::Refused(format!(
            "ledger.newer: sugu.sqlite schema version {} exceeds supported {}",
            current, KNOWN_MAX_VERSION
        )));
    }

    let has_volumes: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='tachyon_volumes')",
            [],
            |r| r.get(0),
        )
        .map_err(map_sqlite_err)?;

    if !has_volumes {
        conn.execute_batch(MIGRATION_0001).map_err(map_sqlite_err)?;
    }

    // Preserve higher compatible version (e.g., Clipbase's 0002 = 2) when present.
    let target_ver = current.max(1);
    conn.execute(
        "INSERT INTO meta (key, value) VALUES ('schema_version', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [target_ver.to_string()],
    )
    .map_err(map_sqlite_err)?;
    conn.execute_batch(&format!("PRAGMA user_version = {target_ver};"))
        .map_err(map_sqlite_err)?;

    Ok(target_ver)
}
