//! One-time rewrites of `tachyon_fts` that run at indexer start. No schema change (baseline D2).
//!
//! - [`ensure_fts_names`]: every name to `fold::fts_name` (NFC, lowercase, no accents), so a
//!   search for `cafe` finds `Café`; sets `fts_name_form = search2`. It also covers databases
//!   from before F11, whose names were not NFC.
//! - [`ensure_fts_keyed`]: every row to the rowid `tachyon_core::db::fts_rowid` gives, so per-row
//!   deletes stop scanning the table; sets `fts_rowid_form = key1`.

use rusqlite::Connection;

use tachyon_core::db::{
    fts_rowid, fts_rows_keyed, get_meta, map_sqlite_err, set_meta, FTS_ROWID_FORM,
    FTS_ROWID_FORM_KEY,
};
use tachyon_core::exit::Result;
use tachyon_core::fold::{self, FTS_FORM_KEY, FTS_FORM_SEARCH};

pub const BATCH: usize = 4_096;

/// Returns the number of names rewritten (0 when the form key already says `search2`).
pub fn ensure_fts_names(conn: &mut Connection) -> Result<usize> {
    if get_meta(conn, FTS_FORM_KEY)?.as_deref() == Some(FTS_FORM_SEARCH) {
        return Ok(0);
    }
    let mut rewritten = 0usize;
    // Walk volumes use negative rowids, so the scan starts at the lowest one.
    let mut last_rowid = i64::MIN;
    loop {
        let batch: Vec<(i64, String)> = {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT rowid, name FROM tachyon_fts WHERE rowid > ?1 ORDER BY rowid LIMIT ?2",
                )
                .map_err(map_sqlite_err)?;
            let rows = stmt
                .query_map([last_rowid, BATCH as i64], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(map_sqlite_err)?;
            let mut v = Vec::new();
            for r in rows {
                v.push(r.map_err(map_sqlite_err)?);
            }
            v
        };
        let Some(&(last, _)) = batch.last() else {
            break;
        };
        last_rowid = last;
        let tx = conn.transaction().map_err(map_sqlite_err)?;
        {
            let mut upd = tx
                .prepare_cached("UPDATE tachyon_fts SET name = ?2 WHERE rowid = ?1")
                .map_err(map_sqlite_err)?;
            for (rowid, name) in &batch {
                let fixed = fold::search_key_cow(name);
                if fixed.as_ref() != name.as_str() {
                    upd.execute(rusqlite::params![rowid, fixed.as_ref()])
                        .map_err(map_sqlite_err)?;
                    rewritten += 1;
                }
            }
        }
        tx.commit().map_err(map_sqlite_err)?;
    }
    set_meta(conn, FTS_FORM_KEY, FTS_FORM_SEARCH)?;
    Ok(rewritten)
}

/// Gives every `tachyon_fts` row its keyed rowid. Rows are read in rowid order in batches; a row
/// whose rowid is already its key is left alone, and a row whose key is taken by another row
/// (a duplicate left by the old scan-and-delete code) is dropped. Rows of a volume that no longer
/// exists are dropped too. Returns the number of rows moved (0 when already converted).
pub fn ensure_fts_keyed(conn: &mut Connection) -> Result<usize> {
    if fts_rows_keyed(conn)? {
        return Ok(0);
    }
    let mut moved = 0usize;
    let mut last_rowid = i64::MIN;
    loop {
        let batch: Vec<FtsRow> = {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT t.rowid, t.name, t.path, t.volume_id, t.frn, v.mode
                     FROM tachyon_fts t LEFT JOIN tachyon_volumes v ON v.id = t.volume_id
                     WHERE t.rowid > ?1 ORDER BY t.rowid LIMIT ?2",
                )
                .map_err(map_sqlite_err)?;
            let rows = stmt
                .query_map(rusqlite::params![last_rowid, BATCH as i64], |r| {
                    Ok(FtsRow {
                        rowid: r.get(0)?,
                        name: r.get(1)?,
                        path: r.get(2)?,
                        volume_id: r.get(3)?,
                        frn: r.get(4)?,
                        mode: r.get(5)?,
                    })
                })
                .map_err(map_sqlite_err)?;
            let mut v = Vec::new();
            for r in rows {
                v.push(r.map_err(map_sqlite_err)?);
            }
            v
        };
        let Some(last) = batch.last() else {
            break;
        };
        last_rowid = last.rowid;
        let tx = conn.transaction().map_err(map_sqlite_err)?;
        {
            let mut del = tx
                .prepare_cached("DELETE FROM tachyon_fts WHERE rowid = ?1")
                .map_err(map_sqlite_err)?;
            let mut ins = tx
                .prepare_cached(
                    "INSERT OR IGNORE INTO tachyon_fts (rowid, name, path, volume_id, frn)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )
                .map_err(map_sqlite_err)?;
            for row in &batch {
                let Some(mode) = row.mode.as_deref() else {
                    del.execute([row.rowid]).map_err(map_sqlite_err)?;
                    continue;
                };
                let key = fts_rowid(mode == "walk", row.volume_id, row.frn);
                if key == row.rowid {
                    continue;
                }
                del.execute([row.rowid]).map_err(map_sqlite_err)?;
                moved += ins
                    .execute(rusqlite::params![
                        key,
                        row.name,
                        row.path,
                        row.volume_id,
                        row.frn
                    ])
                    .map_err(map_sqlite_err)?;
            }
        }
        tx.commit().map_err(map_sqlite_err)?;
    }
    set_meta(conn, FTS_ROWID_FORM_KEY, FTS_ROWID_FORM)?;
    Ok(moved)
}

struct FtsRow {
    rowid: i64,
    name: String,
    path: String,
    volume_id: i64,
    frn: i64,
    mode: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use tachyon_core::db::open_writer;
    use tachyon_core::query::{query_index, QueryFilter};

    #[test]
    fn rewrites_names_to_the_search_form_once() {
        let dir = std::env::temp_dir().join(format!("tachyon-mig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut conn = open_writer(&dir.join("sugu.sqlite"), 2000).unwrap();
        conn.execute(
            "INSERT INTO tachyon_volumes (mount, mode, state) VALUES ('C:\\', 'usn', 'idle')",
            [],
        )
        .unwrap();
        for i in 0..600 {
            let name = format!("Cafe\u{301}_{i}.txt");
            conn.execute(
                "INSERT INTO tachyon_files VALUES (1, ?1, 5, ?2, 1, 'file', 1, 1, 0)",
                rusqlite::params![i, name],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO tachyon_fts (name, path, volume_id, frn) VALUES (?1, ?2, 1, ?3)",
                rusqlite::params![name, format!("C:\\{name}"), i],
            )
            .unwrap();
        }
        let nfc_rows = |c: &Connection| -> usize {
            let mut stmt = c.prepare("SELECT name FROM tachyon_fts").unwrap();
            let names: Vec<String> = stmt
                .query_map([], |r| r.get(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect();
            names.iter().filter(|n| **n == fold::fts_name(n)).count()
        };
        assert_eq!(nfc_rows(&conn), 0);
        assert_eq!(ensure_fts_names(&mut conn).unwrap(), 600);
        assert_eq!(nfc_rows(&conn), 600);
        let hits = query_index(&conn, "café_5", &QueryFilter::default()).unwrap();
        assert!(!hits.results.is_empty());
        let plain = query_index(&conn, "cafe_5", &QueryFilter::default()).unwrap();
        assert!(!plain.results.is_empty(), "no accent typed, still found");
        assert_eq!(
            ensure_fts_names(&mut conn).unwrap(),
            0,
            "second run is a no-op"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn keys_every_row_once_and_drops_duplicates_and_orphans() {
        let dir = std::env::temp_dir().join(format!("tachyon-key-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut conn = open_writer(&dir.join("sugu.sqlite"), 2000).unwrap();
        conn.execute_batch(
            "INSERT INTO tachyon_volumes (id, mount, mode, state) VALUES (1, 'C:\\', 'usn', 'idle');
             INSERT INTO tachyon_volumes (id, mount, mode, state) VALUES (2, 'D:\\w', 'walk', 'idle');",
        )
        .unwrap();
        let ins = |c: &Connection, vol: i64, frn: i64, name: &str| {
            c.execute(
                "INSERT INTO tachyon_fts (name, path, volume_id, frn) VALUES (?1, ?1, ?2, ?3)",
                rusqlite::params![name, vol, frn],
            )
            .unwrap();
        };
        for i in 0..700 {
            ins(&conn, 1, 0x0005_0000_0000_0000 | i, "usn_row");
        }
        ins(&conn, 2, 123_456, "walk_row");
        ins(&conn, 1, 0x0005_0000_0000_0000, "duplicate");
        ins(&conn, 9, 1, "orphan");
        assert_eq!(ensure_fts_keyed(&mut conn).unwrap(), 701);
        let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(count("SELECT COUNT(*) FROM tachyon_fts"), 701);
        assert_eq!(
            count("SELECT COUNT(*) FROM tachyon_fts WHERE rowid = -123456"),
            1
        );
        assert_eq!(
            count("SELECT COUNT(*) FROM tachyon_fts WHERE rowid >= 281474976710656 AND rowid < 562949953421312"),
            700,
            "volume 1 rows sit in its 2^48 band"
        );
        assert_eq!(
            tachyon_core::db::fts_path(&conn, 1, 0x0005_0000_0000_0007).unwrap(),
            Some("usn_row".to_string())
        );
        assert_eq!(
            count("SELECT COUNT(*) FROM tachyon_fts WHERE tachyon_fts MATCH 'usn_row'"),
            700,
            "the trigram index follows the moved rows"
        );
        assert_eq!(
            ensure_fts_keyed(&mut conn).unwrap(),
            0,
            "second run is a no-op"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
