//! Breadth-first directory walk fallback indexer with reparse/cycle safety and ingest exclusions.

use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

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
/// Pause after each chunk commit when disk I/O did not already leave an unlocked window.
pub const WALK_YIELD: Duration = Duration::from_millis(100);

/// `tachyon_meta` key: set to `1` once every FTS row of a walk volume carries the rowid `-frn`.
fn keyed_meta_key(volume_id: i64) -> String {
    format!("volume.{volume_id}.walk_fts_keyed")
}

struct WalkRow {
    frn: i64,
    parent_frn: i64,
    name: String,
    path: String,
    depth: i64,
    kind: &'static str,
    size: Option<i64>,
    mtime: Option<i64>,
    attrs: i64,
}

/// [`walk_directory`] with a stop check (G-V9). Disk reads happen outside any write transaction;
/// entries are buffered and committed in chunks of at most [`WALK_CHUNK_ROWS`] rows so other
/// writers never wait on filesystem I/O or the whole traversal (G-V8). A rebuild keeps the old
/// rows readable until the walk ends, skips unchanged rows, and then deletes rows it did not see.
/// When `stop()` turns true the walk commits its current chunk, marks the volume `stale` and
/// returns with `cancelled` set; nothing is deleted.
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
    let mut had_existing: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM tachyon_files WHERE volume_id = ?1)",
            [volume_id],
            |r| r.get(0),
        )
        .map_err(map_sqlite_err)?;

    if options.rebuild && !keyed_before && had_existing {
        // Rows from before rowid keying cannot be found by rowid: start this volume afresh once.
        crate::busy::retry_busy(stop, || {
            let tx = conn.transaction().map_err(map_sqlite_err)?;
            tx.execute("DELETE FROM tachyon_fts WHERE volume_id = ?1", [volume_id])
                .map_err(map_sqlite_err)?;
            tx.execute(
                "DELETE FROM tachyon_files WHERE volume_id = ?1",
                [volume_id],
            )
            .map_err(map_sqlite_err)?;
            tx.commit().map_err(map_sqlite_err)
        })?;
        had_existing = false;
    }
    let keyed = keyed_before || options.rebuild;

    let mut seen: Option<HashSet<i64>> = (options.rebuild && had_existing).then(HashSet::new);
    let mut report = walk_rows(
        conn,
        root,
        &mount,
        volume_id,
        options,
        keyed,
        had_existing,
        &mut seen,
        stop,
    )?;

    if !report.cancelled
        && report.total_seen > 0
        && report.inserted == 0
        && report.skipped_excluded == report.total_seen
    {
        let _ = crate::busy::retry_busy(stop, || {
            conn.execute(
                "UPDATE tachyon_volumes SET state = 'stale' WHERE id = ?1 AND state = 'indexing'",
                [volume_id],
            )
            .map_err(map_sqlite_err)?;
            Ok(())
        });
        return Err(Error::Refused(
            "exclusion pattern eliminated every entry in the target root".to_string(),
        ));
    }

    crate::busy::retry_busy(stop, || {
        let tx = conn.transaction().map_err(map_sqlite_err)?;
        if report.cancelled {
            tx.execute(
                "UPDATE tachyon_volumes SET state = 'stale' WHERE id = ?1",
                [volume_id],
            )
            .map_err(map_sqlite_err)?;
            return tx.commit().map_err(map_sqlite_err);
        }
        if options.rebuild {
            if let Some(ref seen_set) = seen {
                let stale_frns: Vec<i64> = {
                    let mut stmt = tx
                        .prepare_cached("SELECT frn FROM tachyon_files WHERE volume_id = ?1")
                        .map_err(map_sqlite_err)?;
                    let rows = stmt
                        .query_map([volume_id], |r| r.get::<_, i64>(0))
                        .map_err(map_sqlite_err)?;
                    let mut stale = Vec::new();
                    for row in rows {
                        let frn = row.map_err(map_sqlite_err)?;
                        if !seen_set.contains(&frn) {
                            stale.push(frn);
                        }
                    }
                    stale
                };
                if !stale_frns.is_empty() {
                    let mut del_fts = tx
                        .prepare_cached("DELETE FROM tachyon_fts WHERE rowid = ?1")
                        .map_err(map_sqlite_err)?;
                    let mut del_file = tx
                        .prepare_cached(
                            "DELETE FROM tachyon_files WHERE volume_id = ?1 AND frn = ?2",
                        )
                        .map_err(map_sqlite_err)?;
                    for frn in stale_frns {
                        del_fts
                            .execute([walk_fts_rowid(frn)])
                            .map_err(map_sqlite_err)?;
                        del_file
                            .execute(params![volume_id, frn])
                            .map_err(map_sqlite_err)?;
                    }
                }
            }
            set_meta(&tx, &keyed_meta_key(volume_id), "1")?;
        }
        tx.execute(
            "UPDATE tachyon_volumes SET indexed_at = ?1, state = 'idle' WHERE id = ?2",
            params![now, volume_id],
        )
        .map_err(map_sqlite_err)?;
        tx.commit().map_err(map_sqlite_err)
    })?;

    report.volume_id = volume_id;
    Ok(report)
}

fn flush_walk_chunk(
    conn: &mut Connection,
    volume_id: i64,
    batch: &mut [WalkRow],
    keyed: bool,
    had_existing: bool,
    follow_links: bool,
    stop: &dyn Fn() -> bool,
) -> Result<Duration> {
    if batch.is_empty() {
        return Ok(Duration::ZERO);
    }

    // On a keyed rebuild, check existing rows outside the write lock so unchanged chunks never
    // acquire a write transaction or block concurrent writers.
    if had_existing && keyed {
        let mut dirty: Vec<(&WalkRow, bool)> = Vec::new(); // (row, fts_changed)
        {
            let mut lookup = conn
                .prepare_cached(
                    "SELECT parent_frn, name, depth, kind, size, mtime, attrs
                     FROM tachyon_files WHERE volume_id = ?1 AND frn = ?2",
                )
                .map_err(map_sqlite_err)?;
            type ExistingRow = (i64, String, i64, String, Option<i64>, Option<i64>, i64);
            for row in batch.iter() {
                let existing: Option<ExistingRow> = lookup
                    .query_row(params![volume_id, row.frn], |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                        ))
                    })
                    .optional()
                    .map_err(map_sqlite_err)?;
                match existing {
                    Some((ep, ename, edepth, ekind, esize, emtime, eattrs))
                        if ep == row.parent_frn
                            && ename == row.name
                            && edepth == row.depth
                            && ekind == row.kind
                            && esize == row.size
                            && emtime == row.mtime
                            && eattrs == row.attrs => {}
                    Some((ep, ename, ..)) => {
                        let fts_changed = ep != row.parent_frn || ename != row.name;
                        dirty.push((row, fts_changed));
                    }
                    None => dirty.push((row, true)),
                }
            }
        }
        if dirty.is_empty() {
            return Ok(Duration::ZERO);
        }
        let t0 = Instant::now();
        crate::busy::retry_busy(stop, || {
            let tx = conn.transaction().map_err(map_sqlite_err)?;
            {
                let mut upsert = tx
                    .prepare_cached(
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
                    )
                    .map_err(map_sqlite_err)?;
                let mut del_keyed = tx
                    .prepare_cached("DELETE FROM tachyon_fts WHERE rowid = ?1")
                    .map_err(map_sqlite_err)?;
                let mut ins_fts = tx
                    .prepare_cached(
                        "INSERT INTO tachyon_fts (rowid, name, path, volume_id, frn)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                    )
                    .map_err(map_sqlite_err)?;
                for &(row, fts_changed) in &dirty {
                    upsert
                        .execute(params![
                            volume_id,
                            row.frn,
                            row.parent_frn,
                            row.name,
                            row.depth,
                            row.kind,
                            row.size,
                            row.mtime,
                            row.attrs
                        ])
                        .map_err(map_sqlite_err)?;
                    if fts_changed {
                        let rowid = walk_fts_rowid(row.frn);
                        del_keyed.execute([rowid]).map_err(map_sqlite_err)?;
                        let fts = fold::search_key_cow(&row.name);
                        ins_fts
                            .execute(params![rowid, fts.as_ref(), row.path, volume_id, row.frn])
                            .map_err(map_sqlite_err)?;
                    }
                }
            }
            tx.commit().map_err(map_sqlite_err)
        })?;
        return Ok(t0.elapsed());
    }

    if !had_existing && !follow_links {
        // Ascending frn order makes tachyon_files PK inserts monotonic; reverse order makes
        // tachyon_fts rowid (-frn) inserts monotonic.
        batch.sort_unstable_by_key(|r| r.frn);
    }

    let t0 = Instant::now();
    crate::busy::retry_busy(stop, || {
        let tx = conn.transaction().map_err(map_sqlite_err)?;
        {
            let mut upsert = tx
                .prepare_cached(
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
                )
                .map_err(map_sqlite_err)?;
            let mut ins_fts = tx
                .prepare_cached(
                    "INSERT INTO tachyon_fts (rowid, name, path, volume_id, frn)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )
                .map_err(map_sqlite_err)?;

            if !had_existing && !follow_links {
                // Fresh-volume fast path: write tachyon_files first, then tachyon_fts in a
                // second pass so SQLite's page cache stays hot on each B-tree in turn.
                for row in batch.iter() {
                    upsert
                        .execute(params![
                            volume_id,
                            row.frn,
                            row.parent_frn,
                            row.name,
                            row.depth,
                            row.kind,
                            row.size,
                            row.mtime,
                            row.attrs
                        ])
                        .map_err(map_sqlite_err)?;
                }
                for row in batch.iter().rev() {
                    let rowid = walk_fts_rowid(row.frn);
                    let fts = fold::search_key_cow(&row.name);
                    ins_fts
                        .execute(params![rowid, fts.as_ref(), row.path, volume_id, row.frn])
                        .map_err(map_sqlite_err)?;
                }
            } else {
                let mut del_keyed = tx
                    .prepare_cached("DELETE FROM tachyon_fts WHERE rowid = ?1")
                    .map_err(map_sqlite_err)?;
                let mut del_scan = tx
                    .prepare_cached("DELETE FROM tachyon_fts WHERE volume_id = ?1 AND frn = ?2")
                    .map_err(map_sqlite_err)?;

                for row in batch.iter() {
                    upsert
                        .execute(params![
                            volume_id,
                            row.frn,
                            row.parent_frn,
                            row.name,
                            row.depth,
                            row.kind,
                            row.size,
                            row.mtime,
                            row.attrs
                        ])
                        .map_err(map_sqlite_err)?;

                    let rowid = walk_fts_rowid(row.frn);
                    let fts = fold::search_key_cow(&row.name);
                    if keyed {
                        del_keyed.execute([rowid]).map_err(map_sqlite_err)?;
                        ins_fts
                            .execute(params![rowid, fts.as_ref(), row.path, volume_id, row.frn])
                            .map_err(map_sqlite_err)?;
                    } else {
                        // An append walk over unconverted rows: the old row can only be found by a scan.
                        // The new row is keyed all the same, so no row ever takes an assigned rowid.
                        del_scan
                            .execute(params![volume_id, row.frn])
                            .map_err(map_sqlite_err)?;
                        ins_fts
                            .execute(params![rowid, fts.as_ref(), row.path, volume_id, row.frn])
                            .map_err(map_sqlite_err)?;
                    }
                }
            }
        }
        tx.commit().map_err(map_sqlite_err)
    })?;
    Ok(t0.elapsed())
}

/// Platform directory entry metadata read in a single pass with minimal syscalls.
struct RawDirEntry {
    path: PathBuf,
    name: String,
    is_dir: bool,
    is_symlink: bool,
    size: Option<i64>,
    mtime: Option<i64>,
    attrs: i64,
    #[cfg(unix)]
    dev_ino: (u64, u64),
}

#[cfg(windows)]
fn read_dir_fast(dir: &Path) -> Option<Vec<RawDirEntry>> {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
        FIND_FIRST_EX_LARGE_FETCH, WIN32_FIND_DATAW,
    };

    const DIR_ATTR: u32 = 0x0010;
    const REPARSE_ATTR: u32 = 0x0400;
    const WINDOWS_EPOCH_DIFF_100NS: i64 = 116_444_736_000_000_000;

    let dir_str = dir.to_string_lossy();
    let pattern = format!("{}\\*", dir_str.trim_end_matches(['\\', '/']));
    let wide: Vec<u16> = pattern.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: zeroed WIN32_FIND_DATAW is a valid output buffer.
    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    // SAFETY: `wide` is NUL-terminated; `data` outlives the call.
    let handle = unsafe {
        FindFirstFileExW(
            wide.as_ptr(),
            FindExInfoBasic,
            (&mut data as *mut WIN32_FIND_DATAW).cast(),
            FindExSearchNameMatch,
            std::ptr::null(),
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut out = Vec::new();
    loop {
        let len = data
            .cFileName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(data.cFileName.len());
        let name = String::from_utf16_lossy(&data.cFileName[..len]);
        if name != "." && name != ".." {
            let attrs = data.dwFileAttributes;
            let is_dir = (attrs & DIR_ATTR) != 0;
            let is_symlink = (attrs & REPARSE_ATTR) != 0;
            let size = (!is_dir && !is_symlink).then_some(
                ((u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow)) as i64,
            );
            let ft = ((i64::from(data.ftLastWriteTime.dwHighDateTime)) << 32)
                | i64::from(data.ftLastWriteTime.dwLowDateTime);
            let mtime = (ft > WINDOWS_EPOCH_DIFF_100NS)
                .then_some((ft - WINDOWS_EPOCH_DIFF_100NS) / 10_000_000);
            out.push(RawDirEntry {
                path: dir.join(&name),
                name,
                is_dir,
                is_symlink,
                size,
                mtime,
                attrs: i64::from(attrs),
            });
        }
        // SAFETY: `handle` is a live find handle.
        if unsafe { FindNextFileW(handle, &mut data) } == 0 {
            break;
        }
    }
    // SAFETY: `handle` came from FindFirstFileExW.
    unsafe {
        FindClose(handle);
    }
    Some(out)
}

#[cfg(not(windows))]
fn read_dir_fast(dir: &Path) -> Option<Vec<RawDirEntry>> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    use std::time::UNIX_EPOCH;

    let rd = std::fs::read_dir(dir).ok()?;
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let is_symlink = meta.file_type().is_symlink();
        let is_dir = meta.is_dir();
        let size = (!is_dir && !is_symlink).then_some(meta.len() as i64);
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64);
        out.push(RawDirEntry {
            path,
            name,
            is_dir,
            is_symlink,
            size,
            mtime,
            attrs: 0,
            #[cfg(unix)]
            dev_ino: (meta.dev(), meta.ino()),
        });
    }
    Some(out)
}

#[allow(clippy::too_many_arguments)]
fn walk_rows(
    conn: &mut Connection,
    root: &Path,
    mount: &str,
    volume_id: i64,
    options: &WalkOptions,
    keyed: bool,
    had_existing: bool,
    seen: &mut Option<HashSet<i64>>,
    stop: &dyn Fn() -> bool,
) -> Result<WalkReport> {
    if options.limit.is_none() && !options.follow_links {
        return walk_rows_parallel(
            conn,
            root,
            mount,
            volume_id,
            options,
            keyed,
            had_existing,
            seen,
            stop,
        );
    }
    walk_rows_serial(
        conn,
        root,
        mount,
        volume_id,
        options,
        keyed,
        had_existing,
        seen,
        stop,
    )
}

enum WalkMsg {
    Rows {
        rows: Vec<WalkRow>,
        seen: usize,
        skipped_reparse: usize,
        skipped_excluded: usize,
        stopped_cycle: usize,
    },
}

/// Tracks cumulative write-lock time and chunk count, yielding `WALK_YIELD` once either the
/// `WALK_CHUNK_TIME` budget is spent or two consecutive chunks commit without a natural
/// `WALK_YIELD` unlocked gap. Concurrent writers get in reliably while slow disks pay no extra
/// sleep and fast disks halve the sleep overhead.
struct YieldPacer {
    held_since_yield: Duration,
    chunks_since_yield: usize,
    last_commit: Option<Instant>,
}

impl YieldPacer {
    fn new() -> Self {
        Self {
            held_since_yield: Duration::ZERO,
            chunks_since_yield: 0,
            last_commit: None,
        }
    }

    fn before_flush(&mut self) {
        if self
            .last_commit
            .is_some_and(|prev| prev.elapsed() >= WALK_YIELD)
        {
            self.held_since_yield = Duration::ZERO;
            self.chunks_since_yield = 0;
            self.last_commit = None;
        }
    }

    fn after_flush(&mut self, held: Duration) {
        if held.is_zero() {
            return;
        }
        self.held_since_yield += held;
        self.chunks_since_yield += 1;
        if self.held_since_yield >= WALK_CHUNK_TIME || self.chunks_since_yield >= 2 {
            std::thread::sleep(WALK_YIELD);
            self.held_since_yield = Duration::ZERO;
            self.chunks_since_yield = 0;
            self.last_commit = None;
        } else {
            self.last_commit = Some(Instant::now());
        }
    }
}

/// Parallel pipelined directory reader feeding a single SQLite writer thread.
/// Overlaps multi-directory filesystem I/O with SQLite B-tree/FTS5 writes while polling the
/// caller's `!Sync` `stop` callback on the writer thread.
#[allow(clippy::too_many_arguments)]
fn walk_rows_parallel(
    conn: &mut Connection,
    root: &Path,
    mount: &str,
    volume_id: i64,
    options: &WalkOptions,
    keyed: bool,
    had_existing: bool,
    seen: &mut Option<HashSet<i64>>,
    stop: &dyn Fn() -> bool,
) -> Result<WalkReport> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Condvar, Mutex};

    struct SharedQueue {
        dirs: VecDeque<(PathBuf, i64, i64)>,
        active: usize,
        #[cfg(unix)]
        visited: HashSet<(u64, u64)>,
    }

    let matcher = Excludes::new(options.excludes.clone(), options.default_excludes);
    let cancel = AtomicBool::new(false);
    let mut initial_dirs = VecDeque::with_capacity(WALK_QUEUE_BATCH_LIMIT);
    initial_dirs.push_back((root.to_path_buf(), 1i64, 0i64));
    #[cfg(unix)]
    let mut initial_visited = HashSet::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(m) = std::fs::metadata(root) {
            initial_visited.insert((m.dev(), m.ino()));
        }
    }
    let state = (
        Mutex::new(SharedQueue {
            dirs: initial_dirs,
            active: 0,
            #[cfg(unix)]
            visited: initial_visited,
        }),
        Condvar::new(),
    );

    let workers = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 4))
        .unwrap_or(2);
    let (tx, rx) = mpsc::sync_channel::<WalkMsg>(workers * 4);

    let mut report = WalkReport {
        volume_id,
        inserted: 0,
        skipped_reparse: 0,
        skipped_excluded: 0,
        stopped_cycle: 0,
        total_seen: 0,
        cancelled: false,
    };

    struct CancelOnDrop<'a>(&'a AtomicBool, &'a (Mutex<SharedQueue>, Condvar));
    impl Drop for CancelOnDrop<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
            let _g = self.1 .0.lock().unwrap_or_else(|e| e.into_inner());
            self.1 .1.notify_all();
        }
    }

    let result = std::thread::scope(|scope| -> Result<()> {
        // Drop order inside the scope: `rx` drops first (unblocking any worker stuck in `tx.send`),
        // then `_cancel_on_drop` sets `cancel` and wakes workers in `cv.wait`, then `scope` joins.
        let _cancel_on_drop = CancelOnDrop(&cancel, &state);
        let rx = rx;
        for _ in 0..workers {
            let tx = tx.clone();
            let state = &state;
            let matcher = &matcher;
            let cancel = &cancel;
            scope.spawn(move || {
                let (lock, cv) = state;
                loop {
                    let task = {
                        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if cancel.load(Ordering::Acquire) {
                                return;
                            }
                            if let Some(item) = g.dirs.pop_front() {
                                g.active += 1;
                                break Some(item);
                            }
                            if g.active == 0 {
                                break None;
                            }
                            g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let Some((dir_path, dir_frn, depth)) = task else {
                        return;
                    };

                    let mut local_rows = Vec::new();
                    let mut child_dirs: Vec<(PathBuf, i64, i64)> = Vec::new();
                    let mut local_seen = 0usize;
                    let mut local_reparse = 0usize;
                    let mut local_excluded = 0usize;
                    #[cfg_attr(not(unix), allow(unused_mut))]
                    let mut local_cycle = 0usize;

                    if let Some(entries) = read_dir_fast(&dir_path) {
                        local_rows.reserve(entries.len());
                        for entry in entries {
                            if cancel.load(Ordering::Acquire) {
                                break;
                            }
                            local_seen += 1;
                            let path = entry.path;
                            let name = entry.name;
                            let path_str = path.to_string_lossy().into_owned();
                            let rel = path
                                .strip_prefix(root)
                                .map(|p| p.to_string_lossy())
                                .unwrap_or_else(|_| std::borrow::Cow::Borrowed(&path_str));
                            if matcher.is_excluded(&name, &path_str, &rel) {
                                local_excluded += 1;
                                continue;
                            }
                            if entry.is_symlink {
                                local_reparse += 1;
                                continue;
                            }
                            #[cfg(unix)]
                            if entry.is_dir {
                                let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
                                if !g.visited.insert(entry.dev_ino) {
                                    local_cycle += 1;
                                    continue;
                                }
                            }
                            let frn = stable_walk_id(mount, &path_str);
                            let kind = if entry.is_dir { "dir" } else { "file" };
                            if entry.is_dir {
                                child_dirs.push((path, frn, depth + 1));
                            }
                            local_rows.push(WalkRow {
                                frn,
                                parent_frn: dir_frn,
                                name,
                                path: path_str,
                                depth: depth + 1,
                                kind,
                                size: entry.size,
                                mtime: entry.mtime,
                                attrs: entry.attrs,
                            });
                        }
                    }

                    {
                        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
                        if !cancel.load(Ordering::Acquire) {
                            g.dirs.extend(child_dirs);
                        }
                        g.active -= 1;
                        cv.notify_all();
                    }

                    if local_seen > 0
                        && tx
                            .send(WalkMsg::Rows {
                                rows: local_rows,
                                seen: local_seen,
                                skipped_reparse: local_reparse,
                                skipped_excluded: local_excluded,
                                stopped_cycle: local_cycle,
                            })
                            .is_err()
                    {
                        cancel.store(true, Ordering::Release);
                        let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
                        cv.notify_all();
                        return;
                    }
                }
            });
        }
        drop(tx);

        let mut batch: Vec<WalkRow> = Vec::with_capacity(WALK_CHUNK_ROWS);
        let mut pacer = YieldPacer::new();

        'recv: while let Ok(WalkMsg::Rows {
            rows,
            seen: msg_seen,
            skipped_reparse,
            skipped_excluded,
            stopped_cycle,
        }) = rx.recv()
        {
            report.skipped_reparse += skipped_reparse;
            report.skipped_excluded += skipped_excluded;
            report.stopped_cycle += stopped_cycle;
            let skipped = skipped_reparse + skipped_excluded + stopped_cycle;
            for _ in 0..skipped {
                if stop() {
                    report.cancelled = true;
                    break 'recv;
                }
                report.total_seen += 1;
            }
            let _ = msg_seen;
            for row in rows {
                if stop() {
                    report.cancelled = true;
                    break 'recv;
                }
                report.total_seen += 1;
                if let Some(ref mut seen_set) = seen {
                    seen_set.insert(row.frn);
                }
                batch.push(row);
                report.inserted += 1;
                if batch.len() >= WALK_CHUNK_ROWS {
                    pacer.before_flush();
                    let held = flush_walk_chunk(
                        conn,
                        volume_id,
                        &mut batch,
                        keyed,
                        had_existing,
                        false,
                        stop,
                    )?;
                    batch.clear();
                    pacer.after_flush(held);
                }
            }
        }

        if !batch.is_empty() && !report.cancelled {
            pacer.before_flush();
        }
        flush_walk_chunk(
            conn,
            volume_id,
            &mut batch,
            keyed,
            had_existing,
            false,
            stop,
        )?;
        Ok(())
    });

    result?;
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn walk_rows_serial(
    conn: &mut Connection,
    root: &Path,
    mount: &str,
    volume_id: i64,
    options: &WalkOptions,
    keyed: bool,
    had_existing: bool,
    seen: &mut Option<HashSet<i64>>,
    stop: &dyn Fn() -> bool,
) -> Result<WalkReport> {
    let matcher = Excludes::new(options.excludes.clone(), options.default_excludes);
    let mut queue: VecDeque<(PathBuf, i64, i64)> = VecDeque::with_capacity(WALK_QUEUE_BATCH_LIMIT);
    #[cfg(unix)]
    let mut visited_ids: HashSet<(u64, u64)> = HashSet::new();
    #[cfg(not(unix))]
    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();

    let root_frn = 1i64;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(m) = std::fs::metadata(root) {
            visited_ids.insert((m.dev(), m.ino()));
        }
    }
    #[cfg(not(unix))]
    if options.follow_links {
        if let Ok(canon) = std::fs::canonicalize(root) {
            visited_dirs.insert(canon);
        }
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

    let mut batch: Vec<WalkRow> = Vec::with_capacity(WALK_CHUNK_ROWS);
    let mut pacer = YieldPacer::new();

    'dirs: while let Some((dir_path, dir_frn, depth)) = queue.pop_front() {
        if options.limit.is_some_and(|max| r.inserted >= max) {
            break;
        }
        let Some(entries) = read_dir_fast(&dir_path) else {
            continue;
        };

        for entry in entries {
            if stop() {
                r.cancelled = true;
                break 'dirs;
            }
            r.total_seen += 1;
            let path = entry.path;
            let name = entry.name;
            let path_str = path.to_string_lossy().into_owned();

            let rel = path
                .strip_prefix(root)
                .map(|p| p.to_string_lossy())
                .unwrap_or_else(|_| std::borrow::Cow::Borrowed(&path_str));
            if matcher.is_excluded(&name, &path_str, &rel) {
                r.skipped_excluded += 1;
                continue;
            }

            if entry.is_symlink && !options.follow_links {
                r.skipped_reparse += 1;
                continue;
            }

            let kind = if entry.is_dir {
                "dir"
            } else if entry.is_symlink {
                "link"
            } else {
                "file"
            };

            let is_target_dir = if entry.is_symlink && options.follow_links {
                std::fs::metadata(&path)
                    .map(|m| m.is_dir())
                    .unwrap_or(false)
            } else {
                entry.is_dir
            };

            if is_target_dir {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    let id = if entry.is_symlink {
                        let Ok(m) = std::fs::metadata(&path) else {
                            continue;
                        };
                        (m.dev(), m.ino())
                    } else {
                        entry.dev_ino
                    };
                    if !visited_ids.insert(id) {
                        r.stopped_cycle += 1;
                        continue;
                    }
                }
                #[cfg(not(unix))]
                if options.follow_links {
                    let Ok(canon) = std::fs::canonicalize(&path) else {
                        continue;
                    };
                    if !visited_dirs.insert(canon) {
                        r.stopped_cycle += 1;
                        continue;
                    }
                }
            }

            let frn = stable_walk_id(mount, &path_str);
            if let Some(ref mut seen_set) = seen {
                seen_set.insert(frn);
            }
            batch.push(WalkRow {
                frn,
                parent_frn: dir_frn,
                name,
                path: path_str,
                depth: depth + 1,
                kind,
                size: entry.size,
                mtime: entry.mtime,
                attrs: entry.attrs,
            });
            r.inserted += 1;
            if is_target_dir {
                queue.push_back((path, frn, depth + 1));
            }
            if batch.len() >= WALK_CHUNK_ROWS {
                pacer.before_flush();
                let held = flush_walk_chunk(
                    conn,
                    volume_id,
                    &mut batch,
                    keyed,
                    had_existing,
                    options.follow_links,
                    stop,
                )?;
                batch.clear();
                pacer.after_flush(held);
            }
            if options.limit.is_some_and(|max| r.inserted >= max) {
                break;
            }
        }
    }

    if !batch.is_empty() && !r.cancelled {
        pacer.before_flush();
    }
    flush_walk_chunk(
        conn,
        volume_id,
        &mut batch,
        keyed,
        had_existing,
        options.follow_links,
        stop,
    )?;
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
    {
        let mut upsert = tx
            .prepare_cached(
                "INSERT INTO tachyon_files (volume_id, frn, parent_frn, name, depth, kind, size, mtime, attrs)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(volume_id, frn) DO UPDATE SET
                   parent_frn = excluded.parent_frn, name = excluded.name, depth = excluded.depth,
                   kind = excluded.kind, size = excluded.size, mtime = excluded.mtime,
                   attrs = excluded.attrs",
            )
            .map_err(map_sqlite_err)?;
        while let Some((path, parent_frn, depth)) = queue.pop_front() {
            let Some(entries) = read_dir_fast(&path) else {
                continue;
            };
            for entry in entries {
                if entry.is_symlink {
                    continue;
                }
                let child = entry.path;
                let name = entry.name;
                let child_str = child.to_string_lossy().into_owned();
                let rel = child_str.get(mount_len..).unwrap_or(&child_str);
                if matcher.is_excluded(&name, &child_str, rel) {
                    continue;
                }
                let Some(frn) = frn_of(&child) else { continue };
                let kind = if entry.is_dir { "dir" } else { "file" };
                upsert
                    .execute(params![
                        volume_id,
                        frn,
                        parent_frn,
                        name,
                        depth + 1,
                        kind,
                        entry.size,
                        entry.mtime,
                        entry.attrs
                    ])
                    .map_err(map_sqlite_err)?;
                let fts = fold::search_key_cow(&name);
                put_usn_fts(&tx, volume_id, frn, fts.as_ref(), &child_str)?;
                inserted += 1;
                if entry.is_dir {
                    queue.push_back((child, frn, depth + 1));
                }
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

    #[test]
    fn refused_walk_does_not_leave_volume_indexing() {
        let (base, root) = tree("refused", 3);
        let mut conn = open_writer(&base.join("sugu.sqlite"), 2000).unwrap();
        let opts = WalkOptions {
            excludes: vec!["*".to_string()],
            rebuild: true,
            ..Default::default()
        };
        let err = walk_directory(&mut conn, &root, &opts, 1).unwrap_err();
        assert!(matches!(err, Error::Refused(_)), "got {err:?}");
        let state: String = conn
            .query_row("SELECT state FROM tachyon_volumes", [], |r| r.get(0))
            .unwrap();
        assert_eq!(state, "stale");
        let _ = std::fs::remove_dir_all(&base);
    }
}
