//! Two-phase bulk load of a USN volume (F01).
//!
//! Phase A streams the enumeration into `tachyon_files` in 512-row transactions with no FTS rows
//! and `depth = 0` as an "unvisited" marker. Phase B walks the tree from `root_frn` through the
//! `(volume_id, parent_frn)` index, carrying the parent path down so no row ever resolves its own
//! path. It skips excluded subtrees, writes depth and FTS rows in 512-row transactions, and a
//! final delete removes rows phase B never reached (excluded subtrees, orphans).
//!
//! The caller captures the journal's `next_usn` before enumerating and passes it in: changes made
//! during the load replay on top afterwards, and upserts are idempotent.

use rusqlite::{params, Connection};

use tachyon_core::db::{map_sqlite_err, record_event, set_meta, usn_fts_rowid};
use tachyon_core::excludes::Excludes;
use tachyon_core::exit::Result;
use tachyon_core::fold;
use tachyon_core::paths::join_child_path;

use crate::usn::{UsnRecord, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT};

pub const LOAD_BATCH: usize = 4_096;
/// Low 48 bits of an FRN are the MFT record number; record numbers below 24 are NTFS metafiles.
const MFT_RECORD_MASK: i64 = 0x0000_FFFF_FFFF_FFFF;
const FIRST_USER_RECORD: i64 = 24;

/// Source of enumerated records. The Windows implementation wraps `FSCTL_ENUM_USN_DATA`.
pub trait EnumSource {
    /// Next batch, or `None` when the enumeration is complete.
    fn next_batch(&mut self) -> Result<Option<Vec<UsnRecord>>>;
}

/// In-memory source for tests.
pub struct VecSource(pub Vec<Vec<UsnRecord>>);

impl EnumSource for VecSource {
    fn next_batch(&mut self) -> Result<Option<Vec<UsnRecord>>> {
        if self.0.is_empty() {
            Ok(None)
        } else {
            Ok(Some(self.0.remove(0)))
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InitialReport {
    pub enumerated: usize,
    pub indexed: usize,
    pub excluded_or_orphaned: usize,
}

pub struct LoadTarget<'a> {
    pub volume_id: i64,
    pub mount: &'a str,
    pub root_frn: i64,
}

fn kind_of(attrs: u32) -> &'static str {
    if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
        "dir"
    } else if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        "link"
    } else {
        "file"
    }
}

pub fn initial_load(
    conn: &mut Connection,
    target: &LoadTarget<'_>,
    source: &mut dyn EnumSource,
    excludes: &Excludes,
    captured_next_usn: i64,
    now: i64,
) -> Result<InitialReport> {
    let vol = target.volume_id;
    clear_leftovers(conn, vol)?;
    // Every row this load writes has no size yet. Say so before the first row lands, so a size
    // filter reports `sizes_partial` during the load (a stale `complete` from an earlier
    // generation of the volume would hide it).
    set_meta(conn, &crate::stat_pass::sizes_key(vol), "partial")?;
    conn.execute(
        "UPDATE tachyon_volumes SET state = 'indexing' WHERE id = ?1",
        [vol],
    )
    .map_err(map_sqlite_err)?;
    let mut report = InitialReport::default();

    // Phase A
    let mut pending: Vec<UsnRecord> = Vec::with_capacity(LOAD_BATCH);
    while let Some(batch) = source.next_batch()? {
        for rec in batch {
            report.enumerated += 1;
            if rec.frn == target.root_frn || (rec.frn & MFT_RECORD_MASK) < FIRST_USER_RECORD {
                continue;
            }
            pending.push(rec);
            if pending.len() >= LOAD_BATCH {
                insert_raw(conn, vol, &pending)?;
                pending.clear();
            }
        }
    }
    if !pending.is_empty() {
        insert_raw(conn, vol, &pending)?;
    }

    // Phase B
    let mount_len = target.mount.trim_end_matches(['\\', '/']).len();
    let mut stack: Vec<(i64, String, i64)> = vec![(target.root_frn, target.mount.to_string(), 0)];
    let mut fts_rows: Vec<(i64, String, String, i64)> = Vec::with_capacity(LOAD_BATCH);
    while let Some((dir_frn, dir_path, dir_depth)) = stack.pop() {
        let children: Vec<(i64, String, String)> = {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT frn, name, kind FROM tachyon_files INDEXED BY tachyon_files_parent
                     WHERE volume_id = ?1 AND parent_frn = ?2",
                )
                .map_err(map_sqlite_err)?;
            let rows = stmt
                .query_map(params![vol, dir_frn], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .map_err(map_sqlite_err)?;
            let mut v = Vec::new();
            for r in rows {
                v.push(r.map_err(map_sqlite_err)?);
            }
            v
        };
        for (frn, name, kind) in children {
            let path = join_child_path(&dir_path, &name);
            let rel = path.get(mount_len..).unwrap_or(&path);
            if excludes.is_excluded(&name, &path, rel) {
                continue;
            }
            if kind == "dir" {
                stack.push((frn, path.clone(), dir_depth + 1));
            }
            fts_rows.push((frn, name, path, dir_depth + 1));
            if fts_rows.len() >= LOAD_BATCH {
                report.indexed += fts_rows.len();
                flush_fts(conn, vol, &mut fts_rows)?;
            }
        }
    }
    report.indexed += fts_rows.len();
    flush_fts(conn, vol, &mut fts_rows)?;

    let removed = conn
        .execute(
            "DELETE FROM tachyon_files WHERE volume_id = ?1 AND depth = 0",
            [vol],
        )
        .map_err(map_sqlite_err)?;
    report.excluded_or_orphaned = removed;

    conn.execute(
        "UPDATE tachyon_volumes SET state = 'idle', next_usn = ?2, indexed_at = ?3 WHERE id = ?1",
        params![vol, captured_next_usn, now],
    )
    .map_err(map_sqlite_err)?;
    record_event(
        conn,
        now,
        Some(vol),
        "initial_load",
        &format!(
            "enumerated {}, indexed {}, dropped {}",
            report.enumerated, report.indexed, report.excluded_or_orphaned
        ),
    )?;
    Ok(report)
}

/// A load that started before and never finished (`next_usn` is still 0) leaves rows behind.
/// The final cleanup deletes only rows this load did not reach with `depth = 0`, so a leftover
/// row of a file deleted in the meantime would stay. Start from an empty volume instead.
fn clear_leftovers(conn: &mut Connection, vol: i64) -> Result<()> {
    let any: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM tachyon_files WHERE volume_id = ?1)",
            [vol],
            |r| r.get(0),
        )
        .map_err(map_sqlite_err)?;
    if !any {
        return Ok(());
    }
    let tx = conn.transaction().map_err(map_sqlite_err)?;
    tx.execute("DELETE FROM tachyon_fts WHERE volume_id = ?1", [vol])
        .map_err(map_sqlite_err)?;
    tx.execute("DELETE FROM tachyon_files WHERE volume_id = ?1", [vol])
        .map_err(map_sqlite_err)?;
    tx.commit().map_err(map_sqlite_err)
}

fn insert_raw(conn: &mut Connection, vol: i64, recs: &[UsnRecord]) -> Result<()> {
    let tx = conn.transaction().map_err(map_sqlite_err)?;
    {
        let mut stmt = tx
            .prepare_cached(
                "INSERT INTO tachyon_files (volume_id, frn, parent_frn, name, depth, kind, size, mtime, attrs)
                 VALUES (?1, ?2, ?3, ?4, 0, ?5, NULL, ?6, ?7)
                 ON CONFLICT(volume_id, frn) DO UPDATE SET
                   parent_frn = excluded.parent_frn, name = excluded.name, depth = 0,
                   kind = excluded.kind, mtime = excluded.mtime, attrs = excluded.attrs",
            )
            .map_err(map_sqlite_err)?;
        for r in recs {
            stmt.execute(params![
                vol,
                r.frn,
                r.parent_frn,
                r.name,
                kind_of(r.attrs),
                r.timestamp,
                i64::from(r.attrs)
            ])
            .map_err(map_sqlite_err)?;
        }
    }
    tx.commit().map_err(map_sqlite_err)
}

fn flush_fts(
    conn: &mut Connection,
    vol: i64,
    rows: &mut Vec<(i64, String, String, i64)>,
) -> Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction().map_err(map_sqlite_err)?;
    {
        let mut depth = tx
            .prepare_cached("UPDATE tachyon_files SET depth = ?3 WHERE volume_id = ?1 AND frn = ?2")
            .map_err(map_sqlite_err)?;
        // `clear_leftovers` emptied this volume before Phase A, and Phase B visits every reachable
        // FRN once, so keyed FTS inserts need no per-row DELETE lookup.
        let mut ins = tx
            .prepare_cached(
                "INSERT INTO tachyon_fts (rowid, name, path, volume_id, frn)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )
            .map_err(map_sqlite_err)?;
        for (frn, name, path, d) in rows.iter() {
            depth
                .execute(params![vol, frn, d])
                .map_err(map_sqlite_err)?;
            let rowid = usn_fts_rowid(vol, *frn);
            let fts = fold::search_key_cow(name);
            ins.execute(params![rowid, fts.as_ref(), path, vol, frn])
                .map_err(map_sqlite_err)?;
        }
    }
    tx.commit().map_err(map_sqlite_err)?;
    rows.clear();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usn::USN_REASON_FILE_CREATE;
    use tachyon_core::db::{get_volume, open_writer, upsert_volume};

    fn rec(frn: i64, parent: i64, dir: bool, name: &str) -> UsnRecord {
        UsnRecord {
            usn: 0,
            frn,
            parent_frn: parent,
            reason: USN_REASON_FILE_CREATE,
            attrs: if dir { FILE_ATTRIBUTE_DIRECTORY } else { 0 },
            name: name.to_string(),
            timestamp: Some(1_700_000_000),
        }
    }

    fn setup(label: &str) -> (std::path::PathBuf, Connection, i64) {
        let dir = std::env::temp_dir().join(format!("tachyon-init-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let conn = open_writer(&dir.join("sugu.sqlite"), 2000).unwrap();
        let vol = upsert_volume(&conn, r"C:\", Some(1), "usn", Some(7), Some(5), "idle").unwrap();
        (dir, conn, vol)
    }

    fn target(vol: i64) -> LoadTarget<'static> {
        LoadTarget {
            volume_id: vol,
            mount: r"C:\",
            root_frn: 5,
        }
    }

    #[test]
    fn a_restarted_load_drops_rows_of_files_deleted_since_the_crash() {
        let (dir, mut conn, vol) = setup("restart");
        // Left by a load that died after phase B: a file that no longer exists, with FTS row.
        conn.execute(
            "INSERT INTO tachyon_files VALUES (?1, 777, 5, 'ghost.txt', 1, 'file', 9, 1, 0)",
            [vol],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO tachyon_fts (name, path, volume_id, frn) VALUES ('ghost.txt', 'C:\\ghost.txt', ?1, 777)",
            [vol],
        )
        .unwrap();
        crate::stat_pass::set_sizes_complete(&conn, vol).unwrap();
        let mut src = VecSource(vec![vec![rec(120, 5, true, "a")]]);
        initial_load(
            &mut conn,
            &target(vol),
            &mut src,
            &Excludes::default(),
            10,
            1,
        )
        .unwrap();
        for table in ["tachyon_files", "tachyon_fts"] {
            let ghost: i64 = conn
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE frn = 777"),
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(ghost, 0, "{table} still holds the ghost row");
        }
        let sizes = tachyon_core::db::get_meta(&conn, &crate::stat_pass::sizes_key(vol)).unwrap();
        assert_eq!(
            sizes.as_deref(),
            Some("partial"),
            "a load resets sizes to partial"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn loads_tree_with_depth_paths_and_cursor() {
        let (dir, mut conn, vol) = setup("tree");
        // enumeration order is arbitrary: children before parents, metafiles and root included
        let batches = vec![
            vec![
                rec(1100, 130, false, "deep.txt"),
                rec(130, 120, true, "b"),
                rec(5, 5, true, "."),
                rec(3, 5, false, "$MFT"),
            ],
            vec![
                rec(120, 5, true, "a"),
                rec(131, 5, false, "Cafe\u{301}.txt"),
            ],
        ];
        let mut src = VecSource(batches);
        let rep = initial_load(
            &mut conn,
            &target(vol),
            &mut src,
            &Excludes::default(),
            4096,
            50,
        )
        .unwrap();
        assert_eq!(rep.enumerated, 6);
        assert_eq!(rep.indexed, 4);
        let depth: i64 = conn
            .query_row(
                "SELECT depth FROM tachyon_files WHERE frn = 1100",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(depth, 3);
        let path: String = conn
            .query_row("SELECT path FROM tachyon_fts WHERE frn = 1100", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(path, r"C:\a\b\deep.txt");
        let fts_name: String = conn
            .query_row("SELECT name FROM tachyon_fts WHERE frn = 131", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(
            fts_name, "cafe.txt",
            "FTS holds the search form (fold::fts_name)"
        );
        let metafile: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM tachyon_files WHERE frn IN (3, 5)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(metafile, 0);
        let v = get_volume(&conn, vol).unwrap().unwrap();
        assert_eq!(
            (v.state.as_str(), v.next_usn, v.indexed_at),
            ("idle", 4096, Some(50))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn excluded_subtrees_and_orphans_are_removed_from_both_tables() {
        let (dir, mut conn, vol) = setup("excl");
        let batches = vec![vec![
            rec(120, 5, true, "proj"),
            rec(121, 120, true, "node_modules"),
            rec(122, 121, false, "x.js"),
            rec(123, 120, false, "keep.rs"),
            rec(140, 999, false, "orphan.txt"),
        ]];
        let ex = Excludes::new(Vec::new(), true);
        let rep =
            initial_load(&mut conn, &target(vol), &mut VecSource(batches), &ex, 1, 1).unwrap();
        assert_eq!(rep.indexed, 2);
        assert_eq!(rep.excluded_or_orphaned, 3);
        let names: Vec<String> = conn
            .prepare("SELECT name FROM tachyon_files ORDER BY frn")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(names, vec!["proj", "keep.rs"]);
        let fts: i64 = conn
            .query_row("SELECT COUNT(*) FROM tachyon_fts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fts, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn large_loads_cross_transaction_boundaries_and_replay_is_safe() {
        let (dir, mut conn, vol) = setup("big");
        let mut recs = vec![rec(120, 5, true, "d")];
        for i in 0..1_300 {
            recs.push(rec(1_000 + i, 120, false, &format!("f{i}.txt")));
        }
        let rep = initial_load(
            &mut conn,
            &target(vol),
            &mut VecSource(vec![recs.clone()]),
            &Excludes::default(),
            9,
            1,
        )
        .unwrap();
        assert_eq!(rep.indexed, 1_301);
        // a replayed record on top (change during enumeration) is idempotent
        crate::usn::apply_usn_batch(&mut conn, vol, r"C:\", Some(5), &recs[1..3], 10, 2).unwrap();
        let files: i64 = conn
            .query_row("SELECT COUNT(*) FROM tachyon_files", [], |r| r.get(0))
            .unwrap();
        let fts: i64 = conn
            .query_row("SELECT COUNT(*) FROM tachyon_fts", [], |r| r.get(0))
            .unwrap();
        assert_eq!((files, fts), (1_301, 1_301));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
