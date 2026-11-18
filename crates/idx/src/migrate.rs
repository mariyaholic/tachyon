//! Rewrites `tachyon_fts.name` to NFC for databases built before F11 (baseline 2.6). It runs at
//! indexer start and sets `tachyon_meta` key `fts_name_form` to `nfc1` when done. No schema change.

use rusqlite::Connection;

use tachyon_core::db::{get_meta, map_sqlite_err, set_meta};
use tachyon_core::exit::Result;
use tachyon_core::fold::{self, FTS_FORM_KEY, FTS_FORM_NFC};

pub const BATCH: usize = 512;

/// Returns the number of names rewritten (0 when the form key already says `nfc1`).
pub fn ensure_fts_nfc(conn: &mut Connection) -> Result<usize> {
    if get_meta(conn, FTS_FORM_KEY)?.as_deref() == Some(FTS_FORM_NFC) {
        return Ok(0);
    }
    let mut rewritten = 0usize;
    // Walk volumes use negative rowids, so the scan starts at the lowest one.
    let mut last_rowid = i64::MIN;
    loop {
        let batch: Vec<(i64, String)> = {
            let mut stmt = conn
                .prepare(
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
        for (rowid, name) in &batch {
            let fixed = fold::nfc(name);
            if fixed != *name {
                tx.execute(
                    "UPDATE tachyon_fts SET name = ?2 WHERE rowid = ?1",
                    rusqlite::params![rowid, fixed],
                )
                .map_err(map_sqlite_err)?;
                rewritten += 1;
            }
        }
        tx.commit().map_err(map_sqlite_err)?;
    }
    set_meta(conn, FTS_FORM_KEY, FTS_FORM_NFC)?;
    Ok(rewritten)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tachyon_core::db::open_writer;
    use tachyon_core::query::{query_index, QueryFilter};

    #[test]
    fn rewrites_nfd_names_once() {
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
            names.iter().filter(|n| **n == fold::nfc(n)).count()
        };
        assert_eq!(nfc_rows(&conn), 0);
        assert_eq!(ensure_fts_nfc(&mut conn).unwrap(), 600);
        assert_eq!(nfc_rows(&conn), 600);
        let hits = query_index(&conn, "café_5", &QueryFilter::default()).unwrap();
        assert!(!hits.results.is_empty());
        assert_eq!(
            ensure_fts_nfc(&mut conn).unwrap(),
            0,
            "second run is a no-op"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
