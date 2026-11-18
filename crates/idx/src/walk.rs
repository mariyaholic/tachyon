//! Breadth-first directory walk fallback indexer with reparse/cycle safety and ingest exclusions.

use rusqlite::{params, Connection};
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

use tachyon_core::db::{
    fts_rows_keyed, get_meta, map_sqlite_err, put_usn_fts, set_meta, upsert_volume, walk_fts_rowid,
};
use tachyon_core::excludes::Excludes;
use tachyon_core::exit::{Error, Result};
use tachyon_core::fold;

pub const WALK_QUEUE_BATCH_LIMIT: usize = 64;

#[derive(Debug, Clone, Default)]
pub struct WalkOptions {
    pub excludes: Vec<String>,
    /// Apply `tachyon_core::excludes::DEFAULT` in addition to `excludes` (F10).
    pub default_excludes: bool,
    pub follow_links: bool,
    pub limit: Option<usize>,
    pub rebuild: bool,
}

#[derive(Debug, Clone)]
pub struct WalkReport {
    pub volume_id: i64,
    pub inserted: usize,
    pub skipped_reparse: usize,
    pub skipped_excluded: usize,
    pub stopped_cycle: usize,
    /// Directory entries looked at, excluded ones included.
    pub total_seen: usize,
    /// The stop check turned true before the walk finished (G-V9).
    pub cancelled: bool,
}

pub fn walk_directory(
    conn: &mut Connection,
    root: &Path,
    options: &WalkOptions,
    now: i64,
) -> Result<WalkReport> {
    walk_directory_until(conn, root, options, now, &|| false)
}

/// Rows written per transaction before the walk commits and lets other writers in (G-V8).
pub const WALK_CHUNK_ROWS: usize = 2_000;
/// Longest a walk holds the write lock before it commits, whatever the row count.
pub const WALK_CHUNK_TIME: Duration = Duration::from_millis(250);
/// Pause after each chunk commit. SQLite's busy handler sleeps up to 100 ms between attempts, so a
/// shorter gap lets the walk take the lock back before a waiting writer looks again.
pub const WALK_YIELD: Duration = Duration::from_millis(100);

/// `tachyon_meta` key: set to `1` once every FTS row of a walk volume carries the rowid `-frn`.
fn keyed_meta_key(volume_id: i64) -> String {
    format!("volume.{volume_id}.walk_fts_keyed")
}

/// [`walk_directory`] with a stop check (G-V9). The walk writes in chunks of at most
/// [`WALK_CHUNK_ROWS`] rows or [`WALK_CHUNK_TIME`], so other writers wait for one chunk, not the
/// whole traversal (G-V8). A rebuild keeps the old rows readable until the walk ends and then
/// deletes the rows it did not see. When `stop()` turns true the walk commits its current chunk,
/// marks the volume `stale` and returns with `cancelled` set; nothing is deleted.
pub fn walk_directory_until(
    conn: &mut Connection,
    root: &Path,
    options: &WalkOptions,
    now: i64,
    stop: &dyn Fn() -> bool,
) -> Result<WalkReport> {
    if !root.exists() {
        return Err(Error::NotFound(format!(
            "walk root does not exist: {}",
            root.display()
        )));
    }

    let mount = root.to_string_lossy().into_owned();
    let volume_id = upsert_volume(conn, &mount, None, "walk", None, Some(1), "indexing")?;
    let keyed_before = fts_rows_keyed(conn)?
        || get_meta(conn, &keyed_meta_key(volume_id))?.as_deref() == Some("1");

    let mut chunk = Chunk::begin(conn, stop)?;
    let outcome = walk_rows(
        &mut chunk,
        root,
        &mount,
        volume_id,
        options,
        keyed_before,
        stop,
    );
    let mut report = match outcome {
        Ok(r) => r,
        Err(e) => {
            chunk.rollback();
            return Err(e);
        }
    };
    if !report.cancelled
        && report.total_seen > 0
        && report.inserted == 0
        && report.skipped_excluded == report.total_seen
    {
        chunk.rollback();
        return Err(Error::Refused(
            "exclusion pattern eliminated every entry in the target root".to_string(),
        ));
    }

    let finish = (|| -> Result<()> {
        let c = chunk.conn();
        if report.cancelled {
            c.execute(
                "UPDATE tachyon_volumes SET state = 'stale' WHERE id = ?1",
                [volume_id],
            )
            .map_err(map_sqlite_err)?;
            return Ok(());
        }
        if options.rebuild {
            c.execute(
                "DELETE FROM tachyon_fts WHERE rowid IN (
                   SELECT -frn FROM tachyon_files
                   WHERE volume_id = ?1 AND frn NOT IN (SELECT frn FROM temp.walk_seen))",
                [volume_id],
            )
            .map_err(map_sqlite_err)?;
            c.execute(
                "DELETE FROM tachyon_files
                 WHERE volume_id = ?1 AND frn NOT IN (SELECT frn FROM temp.walk_seen)",
                [volume_id],
            )
            .map_err(map_sqlite_err)?;
            set_meta(c, &keyed_meta_key(volume_id), "1")?;
        }
        c.execute(
            "UPDATE tachyon_volumes SET indexed_at = ?1, state = 'idle' WHERE id = ?2",
            params![now, volume_id],
        )
        .map_err(map_sqlite_err)?;
        Ok(())
    })();
    if let Err(e) = finish {
        chunk.rollback();
        return Err(e);
    }
    chunk.commit()?;
    let _ = conn.execute_batch("DROP TABLE IF EXISTS temp.walk_seen");
    report.volume_id = volume_id;
    Ok(report)
}

/// One open write transaction of a chunked walk.
struct Chunk<'a> {
    conn: &'a mut Connection,
    rows: usize,
    opened: Instant,
}

impl<'a> Chunk<'a> {
    fn begin(conn: &'a mut Connection, stop: &dyn Fn() -> bool) -> Result<Self> {
        conn.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS walk_seen (frn INTEGER PRIMARY KEY);
             DELETE FROM temp.walk_seen;",
        )
        .map_err(map_sqlite_err)?;
        begin_immediate(conn, stop)?;
        Ok(Self {
            conn,
            rows: 0,
            opened: Instant::now(),
        })
    }

    fn conn(&self) -> &Connection {
        self.conn
    }

    /// Commits and opens the next transaction when this one is full or old enough.
    fn wrote_row(&mut self, stop: &dyn Fn() -> bool) -> Result<()> {
        self.rows += 1;
        if self.rows >= WALK_CHUNK_ROWS || self.opened.elapsed() >= WALK_CHUNK_TIME {
            self.conn.execute_batch("COMMIT").map_err(map_sqlite_err)?;
            std::thread::sleep(WALK_YIELD);
            begin_immediate(self.conn, stop)?;
            self.rows = 0;
            self.opened = Instant::now();
        }
        Ok(())
    }

    fn commit(self) -> Result<()> {
        self.conn.execute_batch("COMMIT").map_err(map_sqlite_err)
    }

    fn rollback(self) {
        let _ = self.conn.execute_batch("ROLLBACK");
    }
}

fn begin_immediate(conn: &Connection, stop: &dyn Fn() -> bool) -> Result<()> {
    crate::busy::retry_busy(stop, || {
        conn.execute_batch("BEGIN IMMEDIATE")
            .map_err(map_sqlite_err)
    })
}

fn walk_rows(
    chunk: &mut Chunk<'_>,
    root: &Path,
    mount: &str,
    volume_id: i64,
    options: &WalkOptions,
    keyed_before: bool,
    stop: &dyn Fn() -> bool,
) -> Result<WalkReport> {
    if options.rebuild && !keyed_before {
        // Rows from before rowid keying cannot be found by rowid: start this volume afresh once.
        chunk
            .conn()
            .execute("DELETE FROM tachyon_fts WHERE volume_id = ?1", [volume_id])
            .map_err(map_sqlite_err)?;
        chunk
            .conn()
            .execute(
                "DELETE FROM tachyon_files WHERE volume_id = ?1",
                [volume_id],
            )
            .map_err(map_sqlite_err)?;
    }
    let keyed = keyed_before || options.rebuild;

    let matcher = Excludes::new(options.excludes.clone(), options.default_excludes);
    let mut queue: VecDeque<(PathBuf, i64, i64)> = VecDeque::with_capacity(WALK_QUEUE_BATCH_LIMIT);
    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
    let root_frn = 1i64;
    if let Ok(canon) = std::fs::canonicalize(root) {
        visited_dirs.insert(canon);
    }
    queue.push_back((root.to_path_buf(), root_frn, 0));

    let mut r = WalkReport {
        volume_id,
        inserted: 0,
        skipped_reparse: 0,
        skipped_excluded: 0,
        stopped_cycle: 0,
        total_seen: 0,
        cancelled: false,
    };

    'dirs: while let Some((dir_path, dir_frn, depth)) = queue.pop_front() {
        if options.limit.is_some_and(|max| r.inserted >= max) {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir_path) else {
            continue;
        };

        for entry in entries.flatten() {
            if stop() {
                r.cancelled = true;
                break 'dirs;
            }
            r.total_seen += 1;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let path_str = path.to_string_lossy().into_owned();

            let rel = path
                .strip_prefix(root)
                .map(|r| r.to_string_lossy().into_owned())
                .unwrap_or_else(|_| path_str.clone());
            if matcher.is_excluded(&name, &path_str, &rel) {
                r.skipped_excluded += 1;
                continue;
            }

            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            let is_symlink = meta.file_type().is_symlink() || is_reparse_point(&meta);

            if is_symlink && !options.follow_links {
                r.skipped_reparse += 1;
                continue;
            }

            let kind = if meta.is_dir() {
                "dir"
            } else if is_symlink {
                "link"
            } else {
                "file"
            };

            let is_target_dir = if is_symlink && options.follow_links {
                std::fs::metadata(&path)
                    .map(|m| m.is_dir())
                    .unwrap_or(false)
            } else {
                meta.is_dir()
            };

            if is_target_dir {
                let Ok(canon) = std::fs::canonicalize(&path) else {
                    continue;
                };
                if !visited_dirs.insert(canon) {
                    r.stopped_cycle += 1;
                    continue;
                }
            }

            let frn = stable_walk_id(mount, &path_str);
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64);
            let attrs = file_attributes(&meta);
            let size = if kind == "file" {
                Some(meta.len() as i64)
            } else {
                None
            };

            let c = chunk.conn();
            c.execute(
                "INSERT INTO tachyon_files (volume_id, frn, parent_frn, name, depth, kind, size, mtime, attrs)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(volume_id, frn) DO UPDATE SET
                   parent_frn = excluded.parent_frn,
                   name = excluded.name,
                   depth = excluded.depth,
                   kind = excluded.kind,
                   size = excluded.size,
                   mtime = excluded.mtime,
                   attrs = excluded.attrs",
                params![
                    volume_id,
                    frn,
                    dir_frn,
                    name,
                    depth + 1,
                    kind,
                    size,
                    mtime,
                    attrs
                ],
            )
            .map_err(map_sqlite_err)?;

            if keyed {
                let rowid = walk_fts_rowid(frn);
                c.execute("DELETE FROM tachyon_fts WHERE rowid = ?1", [rowid])
                    .map_err(map_sqlite_err)?;
                c.execute(
                    "INSERT INTO tachyon_fts (rowid, name, path, volume_id, frn)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![rowid, fold::fts_name(&name), path_str, volume_id, frn],
                )
                .map_err(map_sqlite_err)?;
            } else {
                // An append walk over unconverted rows: the old row can only be found by a scan.
                // The new row is keyed all the same, so no row ever takes an assigned rowid.
                c.execute(
                    "DELETE FROM tachyon_fts WHERE volume_id = ?1 AND frn = ?2",
                    params![volume_id, frn],
                )
                .map_err(map_sqlite_err)?;
                c.execute(
                    "INSERT INTO tachyon_fts (rowid, name, path, volume_id, frn)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        walk_fts_rowid(frn),
                        fold::fts_name(&name),
                        path_str,
                        volume_id,
                        frn
                    ],
                )
                .map_err(map_sqlite_err)?;
            }
            c.execute(
                "INSERT OR IGNORE INTO temp.walk_seen (frn) VALUES (?1)",
                [frn],
            )
            .map_err(map_sqlite_err)?;

            r.inserted += 1;
            if is_target_dir {
                queue.push_back((path, frn, depth + 1));
            }
            chunk.wrote_row(stop)?;
            if options.limit.is_some_and(|max| r.inserted >= max) {
                break;
            }
        }
    }
    Ok(r)
}

/// Indexes the subtree below `dir_path` on a USN volume, keyed by real FRNs from `frn_of`
/// (a directory that was moved in from an excluded or unindexed area has no rows yet). Reparse
/// points are never followed. The directory's own row is already written by the USN batch.
#[allow(clippy::too_many_arguments)]
pub fn walk_subtree(
    conn: &mut Connection,
    volume_id: i64,
    mount: &str,
    dir_path: &Path,
    dir_frn: i64,
    dir_depth: i64,
    options: &WalkOptions,
    frn_of: &dyn Fn(&Path) -> Option<i64>,
) -> Result<usize> {
    let matcher = Excludes::new(options.excludes.clone(), options.default_excludes);
    let mount_len = mount.trim_end_matches(['\\', '/']).len();
    let tx = conn.transaction().map_err(map_sqlite_err)?;
    let mut queue: VecDeque<(PathBuf, i64, i64)> = VecDeque::new();
    queue.push_back((dir_path.to_path_buf(), dir_frn, dir_depth));
    let mut inserted = 0usize;
    while let Some((path, parent_frn, depth)) = queue.pop_front() {
        let Ok(entries) = std::fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            let child = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let child_str = child.to_string_lossy().into_owned();
            let rel = child_str.get(mount_len..).unwrap_or(&child_str);
            if matcher.is_excluded(&name, &child_str, rel) {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(&child) else {
                continue;
            };
            if meta.file_type().is_symlink() || is_reparse_point(&meta) {
                continue;
            }
            let Some(frn) = frn_of(&child) else { continue };
            let kind = if meta.is_dir() { "dir" } else { "file" };
            let size = (kind == "file").then_some(meta.len() as i64);
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64);
            tx.execute(
                "INSERT INTO tachyon_files (volume_id, frn, parent_frn, name, depth, kind, size, mtime, attrs)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(volume_id, frn) DO UPDATE SET
                   parent_frn = excluded.parent_frn, name = excluded.name, depth = excluded.depth,
                   kind = excluded.kind, size = excluded.size, mtime = excluded.mtime,
                   attrs = excluded.attrs",
                params![
                    volume_id,
                    frn,
                    parent_frn,
                    name,
                    depth + 1,
                    kind,
                    size,
                    mtime,
                    file_attributes(&meta)
                ],
            )
            .map_err(map_sqlite_err)?;
            put_usn_fts(&tx, volume_id, frn, &fold::fts_name(&name), &child_str)?;
            inserted += 1;
            if kind == "dir" {
                queue.push_back((child, frn, depth + 1));
            }
        }
    }
    tx.commit().map_err(map_sqlite_err)?;
    Ok(inserted)
}

pub fn stable_walk_id(mount: &str, path: &str) -> i64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in mount.as_bytes().iter().chain(path.as_bytes()) {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    // Keep non-negative i64 and avoid colliding with root_frn = 1.
    let positive = (h & 0x7fff_ffff_ffff_ffff) as i64;
    if positive <= 1 {
        2
    } else {
        positive
    }
}

/// User-glob exclusion check kept for callers that have no default-exclude context.
pub fn is_excluded(name: &str, full_path: &str, excludes: &[String]) -> bool {
    Excludes::new(excludes.to_vec(), false).is_excluded(name, full_path, "")
}

/// Real `FILE_ATTRIBUTE_*` bits on Windows; 0 elsewhere (F10).
#[cfg(windows)]
fn file_attributes(meta: &std::fs::Metadata) -> i64 {
    use std::os::windows::fs::MetadataExt;
    i64::from(meta.file_attributes())
}

#[cfg(not(windows))]
fn file_attributes(_meta: &std::fs::Metadata) -> i64 {
    0
}

#[cfg(windows)]
fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT_BIT: u32 = 0x0400;
    (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT_BIT) != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_meta: &std::fs::Metadata) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use tachyon_core::db::{open_writer, upsert_volume};

    #[test]
    fn subtree_walk_writes_frn_keyed_rows_and_honours_excludes() {
        let base = std::env::temp_dir().join(format!("tachyon-sub-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("moved");
        std::fs::create_dir_all(root.join("inner")).unwrap();
        std::fs::create_dir_all(root.join("node_modules")).unwrap();
        std::fs::write(root.join("inner/a.txt"), b"abc").unwrap();
        std::fs::write(root.join("node_modules/x.js"), b"x").unwrap();
        let mut conn = open_writer(&base.join("sugu.sqlite"), 2000).unwrap();
        let mount = base.to_string_lossy().into_owned();
        let vol = upsert_volume(&conn, &mount, Some(1), "usn", Some(1), Some(5), "idle").unwrap();
        let opts = WalkOptions {
            default_excludes: true,
            ..Default::default()
        };
        let frn_of = |p: &Path| Some(stable_walk_id("t", &p.to_string_lossy()));
        let n = walk_subtree(&mut conn, vol, &mount, &root, 77, 1, &opts, &frn_of).unwrap();
        assert_eq!(n, 2);
        let rows: Vec<(String, i64, i64, Option<i64>)> = conn
            .prepare("SELECT name, depth, parent_frn, size FROM tachyon_files ORDER BY depth")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(rows[0].0, "inner");
        assert_eq!((rows[0].1, rows[0].2), (2, 77));
        assert_eq!(
            (rows[1].0.as_str(), rows[1].1, rows[1].3),
            ("a.txt", 3, Some(3))
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    fn tree(label: &str, files: usize) -> (PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!("tachyon-wk-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("root");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        for i in 0..files {
            std::fs::write(root.join("sub").join(format!("f{i}.txt")), b"x").unwrap();
        }
        (base.clone(), root)
    }

    fn counts(conn: &Connection) -> (i64, i64, i64) {
        let f: i64 = conn
            .query_row("SELECT COUNT(*) FROM tachyon_files", [], |r| r.get(0))
            .unwrap();
        let t: i64 = conn
            .query_row("SELECT COUNT(*) FROM tachyon_fts", [], |r| r.get(0))
            .unwrap();
        let neg: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM tachyon_fts WHERE rowid < 0",
                [],
                |r| r.get(0),
            )
            .unwrap();
        (f, t, neg)
    }

    fn rebuild() -> WalkOptions {
        WalkOptions {
            rebuild: true,
            ..Default::default()
        }
    }

    #[test]
    fn rebuild_keys_fts_rows_and_sweeps_what_is_gone() {
        let (base, root) = tree("sweep", 5);
        let mut conn = open_writer(&base.join("sugu.sqlite"), 2000).unwrap();
        walk_directory(&mut conn, &root, &rebuild(), 1).unwrap();
        assert_eq!(counts(&conn), (6, 6, 6), "sub + 5 files, all rowid-keyed");
        std::fs::remove_file(root.join("sub/f0.txt")).unwrap();
        std::fs::write(root.join("new.txt"), b"y").unwrap();
        let r = walk_directory(&mut conn, &root, &rebuild(), 2).unwrap();
        assert!(!r.cancelled);
        assert_eq!(
            counts(&conn),
            (6, 6, 6),
            "f0 swept, new.txt added, no duplicates"
        );
        let gone: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM tachyon_files WHERE name = 'f0.txt'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(gone, 0);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_volume_from_before_keying_is_rebuilt_once() {
        let (base, root) = tree("legacy", 3);
        let mut conn = open_writer(&base.join("sugu.sqlite"), 2000).unwrap();
        // Unkeyed rows, as an older build wrote them: assigned positive rowids.
        walk_directory(&mut conn, &root, &WalkOptions::default(), 1).unwrap();
        conn.execute_batch(
            "CREATE TEMP TABLE old AS SELECT name, path, volume_id, frn FROM tachyon_fts;
             DELETE FROM tachyon_fts;
             INSERT INTO tachyon_fts (rowid, name, path, volume_id, frn)
               SELECT rowid, name, path, volume_id, frn FROM temp.old;",
        )
        .unwrap();
        let (_, t, neg) = counts(&conn);
        assert_eq!((t, neg), (4, 0));
        walk_directory(&mut conn, &root, &rebuild(), 2).unwrap();
        assert_eq!(counts(&conn), (4, 4, 4));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_stopped_walk_keeps_its_rows_and_marks_the_volume_stale() {
        let (base, root) = tree("stop", 50);
        let mut conn = open_writer(&base.join("sugu.sqlite"), 2000).unwrap();
        walk_directory(&mut conn, &root, &rebuild(), 1).unwrap();
        let seen = std::cell::Cell::new(0usize);
        let stop = || {
            seen.set(seen.get() + 1);
            seen.get() > 10
        };
        let r = walk_directory_until(&mut conn, &root, &rebuild(), 2, &stop).unwrap();
        assert!(r.cancelled);
        assert!(r.inserted <= 10);
        assert_eq!(counts(&conn), (51, 51, 51), "no sweep after a stop");
        let state: String = conn
            .query_row("SELECT state FROM tachyon_volumes", [], |r| r.get(0))
            .unwrap();
        assert_eq!(state, "stale");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn another_writer_gets_in_between_chunks() {
        let (base, root) = tree("chunks", WALK_CHUNK_ROWS * 3);
        let db = base.join("sugu.sqlite");
        let mut conn = open_writer(&db, 2000).unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let calls = std::cell::Cell::new(0usize);
        let got_in = std::cell::Cell::new(false);
        let mut writer = None;
        let writer_slot = std::cell::RefCell::new(&mut writer);
        let stop = || {
            calls.set(calls.get() + 1);
            if calls.get() == 10 {
                // The walk holds the lock now; this writer waits for the next chunk boundary.
                let (db, tx) = (db.clone(), tx.clone());
                **writer_slot.borrow_mut() = Some(std::thread::spawn(move || {
                    let c = open_writer(&db, 10_000).unwrap();
                    c.execute_batch("BEGIN IMMEDIATE").unwrap();
                    tx.send(()).unwrap();
                    c.execute_batch("COMMIT").unwrap();
                }));
            }
            if rx.try_recv().is_ok() {
                got_in.set(true);
            }
            false
        };
        walk_directory_until(&mut conn, &root, &rebuild(), 1, &stop).unwrap();
        writer.unwrap().join().unwrap();
        assert!(
            got_in.get(),
            "the other writer only got the lock after the walk ended"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
