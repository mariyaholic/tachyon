//! Size fill (F07). USN records carry no size, so after the initial load a low-priority pass
//! lists each directory once and writes `size` for its files, one transaction per directory.
//!
//! Directory listing reads metadata only (`FindFirstFileExW` with `FindExInfoBasic` on Windows),
//! so it does not hydrate cloud placeholders (F28). Progress lives in `tachyon_meta` key
//! `volume.<id>.sizes` (`partial` or `complete`). Size filters skip `NULL` sizes and the query
//! response reports `sizes_partial` while any volume is partial.

use std::collections::HashMap;

use rusqlite::{params, Connection};

use tachyon_core::db::{map_sqlite_err, resolve_frn_path, set_meta};

use crate::busy::retry_busy;
use tachyon_core::exit::Result;
use tachyon_core::fold;
use tachyon_core::paths::{join_child_path, FrnCache};

/// One directory entry from a lister.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: i64,
}

pub trait DirLister {
    /// Entries of `dir`, or `None` when it cannot be read (the pass skips it).
    fn list(&self, dir: &str) -> Option<Vec<ListedEntry>>;
}

/// `std::fs` lister. `metadata()` on a directory entry does not read file content.
pub struct FsLister;

impl DirLister for FsLister {
    fn list(&self, dir: &str) -> Option<Vec<ListedEntry>> {
        let rd = std::fs::read_dir(dir.replace('\\', std::path::MAIN_SEPARATOR_STR)).ok()?;
        let mut out = Vec::new();
        for e in rd.flatten() {
            let Ok(md) = e.metadata() else { continue };
            out.push(ListedEntry {
                name: e.file_name().to_string_lossy().into_owned(),
                is_dir: md.is_dir(),
                size: md.len() as i64,
            });
        }
        Some(out)
    }
}

/// `FindFirstFileExW` lister with `FindExInfoBasic` and large fetch (Windows).
#[cfg(windows)]
pub struct FindLister;

#[cfg(windows)]
impl DirLister for FindLister {
    fn list(&self, dir: &str) -> Option<Vec<ListedEntry>> {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::Storage::FileSystem::{
            FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
            FIND_FIRST_EX_LARGE_FETCH, WIN32_FIND_DATAW,
        };

        const DIR_ATTR: u32 = 0x10;
        let pattern = format!("{}\\*", dir.trim_end_matches(['\\', '/']));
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
                out.push(ListedEntry {
                    name,
                    is_dir: data.dwFileAttributes & DIR_ATTR != 0,
                    size: ((u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow))
                        as i64,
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
}

/// Lowers the calling thread's priority so the pass stays out of the way.
#[cfg(windows)]
pub fn lower_thread_priority() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    };
    // SAFETY: the pseudo handle of the current thread is always valid.
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

#[cfg(not(windows))]
pub fn lower_thread_priority() {}

pub fn sizes_key(volume_id: i64) -> String {
    format!("volume.{volume_id}.sizes")
}

/// Marks sizes complete for volumes whose indexer writes sizes itself (walk mode).
pub fn set_sizes_complete(conn: &Connection, volume_id: i64) -> Result<()> {
    set_meta(conn, &sizes_key(volume_id), "complete")
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatReport {
    pub dirs: usize,
    pub sized: usize,
    pub cancelled: bool,
}

/// Maximum pending size updates buffered before committing a short write transaction.
const STAT_WRITE_BATCH: usize = 512;

/// Fills sizes for every file of the volume. `stop` is polled between directories.
pub fn fill_sizes(
    conn: &mut Connection,
    volume_id: i64,
    mount: &str,
    root_frn: i64,
    lister: &dyn DirLister,
    stop: &dyn Fn() -> bool,
) -> Result<StatReport> {
    retry_busy(stop, || set_meta(conn, &sizes_key(volume_id), "partial"))?;
    let mut report = StatReport::default();
    let mut stack: Vec<(i64, String)> = vec![(root_frn, mount.to_string())];
    let mut pending: Vec<(i64, i64)> = Vec::with_capacity(STAT_WRITE_BATCH);
    while let Some((dir_frn, dir_path)) = stack.pop() {
        if stop() {
            // Leave unsaved buffered rows for the next pass (`sizes` remains `partial`), so
            // cancellation returns promptly and never turns into Err(Busy) under lock contention.
            pending.clear();
            report.cancelled = true;
            return Ok(report);
        }
        let children: Vec<(i64, String, String, Option<i64>)> = {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT frn, name, kind, size FROM tachyon_files INDEXED BY tachyon_files_parent
                     WHERE volume_id = ?1 AND parent_frn = ?2",
                )
                .map_err(map_sqlite_err)?;
            let rows = stmt
                .query_map(params![volume_id, dir_frn], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })
                .map_err(map_sqlite_err)?;
            let mut v = Vec::new();
            for r in rows {
                v.push(r.map_err(map_sqlite_err)?);
            }
            v
        };
        let mut by_name: HashMap<String, i64> = HashMap::new();
        for (frn, name, kind, size) in &children {
            if kind == "dir" {
                stack.push((*frn, join_child_path(&dir_path, name)));
            } else if size.is_none() {
                by_name.insert(fold::key(name), *frn);
            }
        }
        report.dirs += 1;
        if by_name.is_empty() {
            continue;
        }
        let Some(listed) = lister.list(&dir_path) else {
            continue;
        };
        for e in listed.iter().filter(|e| !e.is_dir) {
            if let Some(&frn) = by_name.get(&fold::key(&e.name)) {
                pending.push((frn, e.size));
            }
        }
        if pending.len() >= STAT_WRITE_BATCH {
            // Short batched transaction; busy writes are retried and yield to the journal pump.
            report.sized += retry_busy(stop, || write_size_batch(conn, volume_id, &pending))?;
            pending.clear();
            std::thread::yield_now();
        }
    }
    if !pending.is_empty() {
        report.sized += retry_busy(stop, || write_size_batch(conn, volume_id, &pending))?;
    }
    retry_busy(stop, || set_meta(conn, &sizes_key(volume_id), "complete"))?;
    Ok(report)
}

/// Writes a batch of `(frn, size)` updates in one short transaction. Returns the rows changed.
fn write_size_batch(
    conn: &mut Connection,
    volume_id: i64,
    updates: &[(i64, i64)],
) -> Result<usize> {
    let tx = conn.transaction().map_err(map_sqlite_err)?;
    let mut sized = 0;
    {
        let mut upd = tx
            .prepare_cached(
                "UPDATE tachyon_files SET size = ?3
                 WHERE volume_id = ?1 AND frn = ?2 AND (size IS NULL OR size <> ?3)",
            )
            .map_err(map_sqlite_err)?;
        for &(frn, size) in updates {
            sized += upd
                .execute(params![volume_id, frn, size])
                .map_err(map_sqlite_err)?;
        }
    }
    tx.commit().map_err(map_sqlite_err)?;
    Ok(sized)
}

/// Re-reads the size of specific files (create, extend, truncate, overwrite records).
/// Groups files by parent directory so each directory is listed once outside the write lock.
pub fn refresh_sizes(
    conn: &mut Connection,
    volume_id: i64,
    mount: &str,
    root_frn: Option<i64>,
    frns: &[i64],
    lister: &dyn DirLister,
) -> Result<usize> {
    if frns.is_empty() {
        return Ok(0);
    }
    let mut cache = FrnCache::default();
    let mut by_dir: HashMap<String, Vec<(i64, String)>> = HashMap::new();
    for &frn in frns {
        let path = resolve_frn_path(conn, &mut cache, volume_id, frn, mount, root_frn)?;
        let dir = tachyon_core::access::parent_dir(&path);
        let name = path[dir.len()..].trim_start_matches(['\\', '/']);
        if dir.is_empty() || name.is_empty() {
            continue;
        }
        by_dir
            .entry(dir.to_string())
            .or_default()
            .push((frn, fold::key(name)));
    }
    let mut updates: Vec<(i64, i64)> = Vec::with_capacity(frns.len());
    for (dir, targets) in by_dir {
        let Some(listed) = lister.list(&dir) else {
            continue;
        };
        if targets.len() == 1 {
            let (frn, ref want) = targets[0];
            if let Some(e) = listed
                .iter()
                .find(|e| !e.is_dir && fold::key(&e.name) == *want)
            {
                updates.push((frn, e.size));
            }
        } else {
            let want_map: HashMap<String, i64> = targets.into_iter().map(|(f, n)| (n, f)).collect();
            for e in listed.iter().filter(|e| !e.is_dir) {
                if let Some(&frn) = want_map.get(&fold::key(&e.name)) {
                    updates.push((frn, e.size));
                }
            }
        }
    }
    if updates.is_empty() {
        return Ok(0);
    }
    let tx = conn.transaction().map_err(map_sqlite_err)?;
    let mut updated = 0;
    {
        let mut upd = tx
            .prepare_cached("UPDATE tachyon_files SET size = ?3 WHERE volume_id = ?1 AND frn = ?2")
            .map_err(map_sqlite_err)?;
        for &(frn, size) in &updates {
            updated += upd
                .execute(params![volume_id, frn, size])
                .map_err(map_sqlite_err)?;
        }
    }
    tx.commit().map_err(map_sqlite_err)?;
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use tachyon_core::db::{get_meta, open_writer, upsert_volume};

    struct Fake(HashMap<String, Vec<ListedEntry>>);

    impl DirLister for Fake {
        fn list(&self, dir: &str) -> Option<Vec<ListedEntry>> {
            self.0.get(dir).cloned()
        }
    }

    fn entry(name: &str, size: i64) -> ListedEntry {
        ListedEntry {
            name: name.into(),
            is_dir: false,
            size,
        }
    }

    fn setup(label: &str) -> (std::path::PathBuf, Connection, i64) {
        let dir = std::env::temp_dir().join(format!("tachyon-stat-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let conn = open_writer(&dir.join("sugu.sqlite"), 2000).unwrap();
        let vol = upsert_volume(&conn, r"C:\", Some(1), "usn", Some(1), Some(5), "idle").unwrap();
        for (frn, parent, name, kind) in [
            (100, 5, "d", "dir"),
            (101, 100, "A.TXT", "file"),
            (102, 5, "top.bin", "file"),
            (103, 100, "gone.dat", "file"),
        ] {
            conn.execute(
                "INSERT INTO tachyon_files VALUES (?1,?2,?3,?4,1,?5,NULL,1,0)",
                params![vol, frn, parent, name, kind],
            )
            .unwrap();
        }
        (dir, conn, vol)
    }

    fn size_of(conn: &Connection, frn: i64) -> Option<i64> {
        conn.query_row(
            "SELECT size FROM tachyon_files WHERE frn = ?1",
            [frn],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn fake() -> Fake {
        let mut m = HashMap::new();
        m.insert(
            r"C:\".to_string(),
            vec![entry("top.bin", 7), entry("zzz", 1)],
        );
        m.insert(r"C:\d".to_string(), vec![entry("a.txt", 42)]);
        Fake(m)
    }

    #[test]
    fn size_pass_survives_a_writer_that_holds_the_lock_longer_than_its_timeout() {
        let (dir, _setup_conn, vol) = setup("busy");
        let db = dir.join("sugu.sqlite");
        // The size pass has a 20 ms busy timeout; the other writer holds the lock for 120 ms.
        let mut conn = open_writer(&db, 20).unwrap();
        let holder = crate::busy::lock_holder(db.clone(), 3, std::time::Duration::from_millis(120));
        let rep = fill_sizes(&mut conn, vol, r"C:\", 5, &fake(), &|| false)
            .expect("Busy is retried, not returned");
        holder.join().unwrap();
        assert!(!rep.cancelled);
        assert_eq!(size_of(&conn, 101), Some(42));
        assert_eq!(
            get_meta(&conn, &sizes_key(vol)).unwrap().as_deref(),
            Some("complete")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fills_sizes_matching_names_case_insensitively() {
        let (dir, mut conn, vol) = setup("fill");
        let rep = fill_sizes(&mut conn, vol, r"C:\", 5, &fake(), &|| false).unwrap();
        assert_eq!(rep.sized, 2);
        assert_eq!(size_of(&conn, 101), Some(42));
        assert_eq!(size_of(&conn, 102), Some(7));
        assert_eq!(size_of(&conn, 103), None, "unlisted file keeps NULL");
        assert_eq!(
            get_meta(&conn, &sizes_key(vol)).unwrap().as_deref(),
            Some("complete")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_leaves_progress_partial() {
        let (dir, mut conn, vol) = setup("cancel");
        let polls = Cell::new(0);
        let stop = || {
            polls.set(polls.get() + 1);
            polls.get() > 1
        };
        let rep = fill_sizes(&mut conn, vol, r"C:\", 5, &fake(), &stop).unwrap();
        assert!(rep.cancelled);
        assert_eq!(
            get_meta(&conn, &sizes_key(vol)).unwrap().as_deref(),
            Some("partial")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refresh_updates_named_files_only() {
        let (dir, mut conn, vol) = setup("refresh");
        let n = refresh_sizes(&mut conn, vol, r"C:\", Some(5), &[101, 102], &fake()).unwrap();
        assert_eq!(n, 2);
        assert_eq!(size_of(&conn, 101), Some(42));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fs_lister_reads_a_real_directory() {
        let dir = std::env::temp_dir().join(format!("tachyon-fsl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("f.txt"), b"12345").unwrap();
        let mut got = FsLister.list(dir.to_str().unwrap()).unwrap();
        got.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(got[0].name, "f.txt");
        assert_eq!(got[0].size, 5);
        assert!(got[1].is_dir);
        assert!(FsLister.list("/no/such/dir/zz").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_under_write_contention_returns_cancelled_not_busy() {
        let (dir, _setup_conn, vol) = setup("cancel-busy");
        let db = dir.join("sugu.sqlite");
        let mut conn = open_writer(&db, 20).unwrap();
        let polls = Cell::new(0);
        let holder = open_writer(&db, 2000).unwrap();
        let stop = || {
            let n = polls.get() + 1;
            polls.set(n);
            if n == 2 {
                // Acquire the write lock right before cancellation triggers.
                holder.execute_batch("BEGIN IMMEDIATE").unwrap();
                return true;
            }
            false
        };
        let rep = fill_sizes(&mut conn, vol, r"C:\", 5, &fake(), &stop)
            .expect("cancel must return Ok(cancelled), not Busy");
        holder.execute_batch("ROLLBACK").unwrap();
        assert!(rep.cancelled);
        assert_eq!(
            get_meta(&conn, &sizes_key(vol)).unwrap().as_deref(),
            Some("partial")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
