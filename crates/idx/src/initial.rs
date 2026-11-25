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

use crate::busy::retry_busy;
use crate::usn::{UsnRecord, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT};

pub const LOAD_BATCH: usize = 512;
/// Rows per FTS transaction in phase B. FTS5 keeps new terms in memory only while rowids rise:
/// an insert at or below the last rowid written (or any delete) flushes them to a new on-disk
/// segment first. Phase B visits rows in tree order, not rowid order, so each batch is sorted by
/// rowid; a batch then costs one segment instead of one per row, and the merge work that grows
/// with the segment count stays flat.
pub const FTS_BATCH: usize = 8192;

static LOAD_GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Waits until no other volume of this process is in its initial load, checking `stop` four
/// times a second. `None` when stopped first.
pub fn acquire_load_gate(stop: &dyn Fn() -> bool) -> Option<std::sync::MutexGuard<'static, ()>> {
    loop {
        match LOAD_GATE.try_lock() {
            Ok(g) => return Some(g),
            Err(std::sync::TryLockError::Poisoned(p)) => return Some(p.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {}
        }
        if stop() {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}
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
    /// `stop` was set before the load finished; the volume still has cursor 0.
    pub cancelled: bool,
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
    initial_load_until(
        conn,
        target,
        source,
        excludes,
        captured_next_usn,
        now,
        &|| false,
    )
}

/// Page cache for the load's connection, in KiB (SQLite's negative `cache_size`). Phase B looks
/// up every directory's children through the parent index and the FTS insert merges segments;
/// with the 2 MiB resident cache both re-read the same pages from the file over and over. 32 MiB
/// stays inside the indexer's 120 MB load budget and is dropped again when the load ends.
const LOAD_CACHE_KIB: i64 = 32 * 1024;
const RESIDENT_CACHE_KIB: i64 = 2 * 1024;

/// [`initial_load`] that checks `stop` between batches and returns early with `cancelled` set.
/// Every write transaction is retried while another connection holds the write lock (the size
/// pass or another drive's load), so a busy database delays the load instead of failing it.
/// A failed load starts again from nothing, so giving up here would cost a full re-read of the
/// disk.
pub fn initial_load_until(
    conn: &mut Connection,
    target: &LoadTarget<'_>,
    source: &mut dyn EnumSource,
    excludes: &Excludes,
    captured_next_usn: i64,
    now: i64,
    stop: &dyn Fn() -> bool,
) -> Result<InitialReport> {
    set_cache(conn, LOAD_CACHE_KIB);
    let out = load(conn, target, source, excludes, captured_next_usn, now, stop);
    set_cache(conn, RESIDENT_CACHE_KIB);
    out
}

fn set_cache(conn: &Connection, kib: i64) {
    let _ = conn.execute_batch(&format!("PRAGMA cache_size = -{kib};"));
}

fn load(
    conn: &mut Connection,
    target: &LoadTarget<'_>,
    source: &mut dyn EnumSource,
    excludes: &Excludes,
    captured_next_usn: i64,
    now: i64,
    stop: &dyn Fn() -> bool,
) -> Result<InitialReport> {
    let vol = target.volume_id;
    retry_busy(stop, || clear_leftovers(conn, vol))?;
    // Every row this load writes has no size yet. Say so before the first row lands, so a size
    // filter reports `sizes_partial` during the load (a stale `complete` from an earlier
    // generation of the volume would hide it).
    retry_busy(stop, || {
        set_meta(conn, &crate::stat_pass::sizes_key(vol), "partial")?;
        set_meta(conn, &crate::links::links_key(vol), "partial")?;
        conn.execute(
            "UPDATE tachyon_volumes SET state = 'indexing' WHERE id = ?1",
            [vol],
        )
        .map_err(map_sqlite_err)?;
        Ok(())
    })?;
    let mut report = InitialReport::default();

    // Phase A
    let mut pending: Vec<UsnRecord> = Vec::new();
    while let Some(batch) = source.next_batch()? {
        if stop() {
            report.cancelled = true;
            return Ok(report);
        }
        for rec in batch {
            report.enumerated += 1;
            if rec.frn == target.root_frn || (rec.frn & MFT_RECORD_MASK) < FIRST_USER_RECORD {
                continue;
            }
            pending.push(rec);
            if pending.len() >= LOAD_BATCH {
                retry_busy(stop, || insert_raw(conn, vol, &pending))?;
                pending.clear();
            }
        }
    }
    if !pending.is_empty() {
        retry_busy(stop, || insert_raw(conn, vol, &pending))?;
    }

    // Phase B
    let mount_len = target.mount.trim_end_matches(['\\', '/']).len();
    let mut stack: Vec<(i64, String, i64)> = vec![(target.root_frn, target.mount.to_string(), 0)];
    let mut fts_rows: Vec<(i64, String, String, i64)> = Vec::new(); // frn, name, path, depth
    while let Some((dir_frn, dir_path, dir_depth)) = stack.pop() {
        if stop() {
            report.cancelled = true;
            return Ok(report);
        }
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
            if fts_rows.len() >= FTS_BATCH {
                retry_busy(stop, || flush_fts(conn, vol, &mut fts_rows))?;
                report.indexed += fts_rows.len();
                fts_rows.clear();
            }
        }
    }
    report.indexed += fts_rows.len();
    retry_busy(stop, || flush_fts(conn, vol, &mut fts_rows))?;
    fts_rows.clear();

    report.excluded_or_orphaned = retry_busy(stop, || {
        conn.execute(
            "DELETE FROM tachyon_files WHERE volume_id = ?1 AND depth = 0",
            [vol],
        )
        .map_err(map_sqlite_err)
    })?;

    retry_busy(stop, || {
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
        )
    })?;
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
    tachyon_core::db::wipe_volume_rows(&tx, vol)?;
    tx.commit().map_err(map_sqlite_err)
}

/// Writes one enumeration batch. A file with several hard links can come back once per name;
/// the first name takes the file's row and each later one gets a link row (see `links`).
fn insert_raw(conn: &mut Connection, vol: i64, recs: &[UsnRecord]) -> Result<()> {
    let tx = conn.transaction().map_err(map_sqlite_err)?;
    {
        let mut stmt = tx
            .prepare_cached(
                "INSERT INTO tachyon_files (volume_id, frn, parent_frn, name, depth, kind, size, mtime, attrs)
                 VALUES (?1, ?2, ?3, ?4, 0, ?5, NULL, ?6, ?7)
                 ON CONFLICT(volume_id, frn) DO NOTHING",
            )
            .map_err(map_sqlite_err)?;
        let mut place = tx
            .prepare_cached(
                "SELECT parent_frn, name FROM tachyon_files WHERE volume_id = ?1 AND frn = ?2",
            )
            .map_err(map_sqlite_err)?;
        for r in recs {
            let kind = kind_of(r.attrs);
            let added = stmt
                .execute(params![
                    vol,
                    r.frn,
                    r.parent_frn,
                    r.name,
                    kind,
                    r.timestamp,
                    i64::from(r.attrs)
                ])
                .map_err(map_sqlite_err)?;
            if added > 0 || kind != "file" {
                continue;
            }
            let (parent, name): (i64, String) = place
                .query_row(params![vol, r.frn], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(map_sqlite_err)?;
            if parent == r.parent_frn && fold::key(&name) == fold::key(&r.name) {
                continue;
            }
            stmt.execute(params![
                vol,
                crate::links::link_frn(r.parent_frn, &r.name),
                r.parent_frn,
                r.name,
                kind,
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
    rows: &mut [(i64, String, String, i64)],
) -> Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    rows.sort_unstable_by_key(|r| usn_fts_rowid(vol, r.0));
    let tx = conn.transaction().map_err(map_sqlite_err)?;
    {
        let mut depth = tx
            .prepare_cached("UPDATE tachyon_files SET depth = ?3 WHERE volume_id = ?1 AND frn = ?2")
            .map_err(map_sqlite_err)?;
        // The load started from an empty volume (`clear_leftovers`), so no row has an FTS entry
        // yet and the insert needs no delete before it. A delete would flush the pending terms.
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
            ins.execute(params![
                usn_fts_rowid(vol, *frn),
                fold::fts_name(name),
                path,
                vol,
                frn
            ])
            .map_err(map_sqlite_err)?;
        }
    }
    tx.commit().map_err(map_sqlite_err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usn::USN_REASON_FILE_CREATE;
    use std::time::Duration;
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
    fn a_file_enumerated_under_two_names_keeps_both() {
        let (dir, mut conn, vol) = setup("links");
        let opts = Excludes::new(vec![], true);
        // C:\Windows (30) > System32 (31), WinSxS (32); file 100 is listed under both
        let recs = vec![
            rec(30, 5, true, "Windows"),
            rec(31, 30, true, "System32"),
            rec(32, 30, true, "WinSxS"),
            rec(100, 32, false, "notepad.exe"),
            rec(100, 31, false, "notepad.exe"),
            rec(100, 32, false, "notepad.exe"),
        ];
        let rep = initial_load(
            &mut conn,
            &target(vol),
            &mut VecSource(vec![recs]),
            &opts,
            9,
            1,
        )
        .unwrap();
        assert_eq!(rep.indexed, 3);
        let path: String = conn
            .query_row(
                "SELECT path FROM tachyon_fts WHERE rowid = ?1",
                [usn_fts_rowid(
                    vol,
                    crate::links::link_frn(31, "notepad.exe"),
                )],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(path, r"C:\Windows\System32\notepad.exe");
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

    #[test]
    fn a_load_waits_out_a_writer_that_holds_the_lock_past_the_busy_timeout() {
        let (dir, mut conn, vol) = setup("busy");
        // 2.5 s per hold against a 2 s busy timeout: without the retry the first batch fails.
        let holder =
            crate::busy::lock_holder(dir.join("sugu.sqlite"), 2, Duration::from_millis(2_500));
        let batch: Vec<UsnRecord> = (0..600)
            .map(|i| rec(100 + i, 5, false, &format!("f{i}.txt")))
            .collect();
        let mut src = VecSource(vec![batch]);
        let r = initial_load(
            &mut conn,
            &target(vol),
            &mut src,
            &Excludes::default(),
            10,
            1,
        )
        .unwrap();
        holder.join().unwrap();
        assert_eq!((r.indexed, r.cancelled), (600, false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stopped_load_returns_cancelled_without_a_cursor() {
        let (dir, mut conn, vol) = setup("cancel");
        let mut src = VecSource(vec![
            vec![rec(120, 5, true, "a")],
            vec![rec(121, 120, false, "b")],
        ]);
        let r = initial_load_until(
            &mut conn,
            &target(vol),
            &mut src,
            &Excludes::default(),
            10,
            1,
            &|| true,
        )
        .unwrap();
        assert!(r.cancelled);
        assert_eq!(get_volume(&conn, vol).unwrap().unwrap().next_usn, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `cargo test -p tachyon-idx --release --lib load_speed -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn load_speed() {
        let (dir, mut conn, vol) = setup("speed");
        let n: i64 = std::env::var("N")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(300_000);
        // Entry i sits in folder i / 20 (folder 0 is the root), and entries below n / 20 are the
        // folders. Each folder holds 20 entries and the tree is about log20(n) deep.
        let mut batches = Vec::new();
        let mut b = Vec::new();
        let frn_of = |i: i64| 1000 + i;
        for i in 0..n {
            let d = i / 20;
            let parent = if d == 0 { 5 } else { frn_of(d) };
            let dir = i < n / 20;
            b.push(rec(frn_of(i), parent, dir, &format!("name_{i}_report.txt")));
            if b.len() == 4096 {
                batches.push(std::mem::take(&mut b));
            }
        }
        batches.push(b);
        let t = std::time::Instant::now();
        let mut src = VecSource(batches);
        let r = initial_load(
            &mut conn,
            &target(vol),
            &mut src,
            &Excludes::new(vec![], true),
            10,
            1,
        )
        .unwrap();
        eprintln!("{n} records: indexed {} in {:?}", r.indexed, t.elapsed());

        // One journal batch on the loaded volume: 256 deletes of leaf files and 256 changes
        // under a folder that is not indexed (each drops its subtree, which is empty).
        let mut batch = Vec::new();
        for i in 0..256 {
            let mut d = rec(frn_of(n - 1 - i), 5, false, "gone.txt");
            d.reason = crate::usn::USN_REASON_FILE_DELETE;
            batch.push(d);
            batch.push(rec(9_000_000_000 + i, 8_999_999_999, false, "tmp.txt"));
        }
        let t = std::time::Instant::now();
        crate::usn::apply_usn_batch(&mut conn, vol, r"C:\", Some(5), &batch, 20, 1).unwrap();
        eprintln!("apply of {} records: {:?}", batch.len(), t.elapsed());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
