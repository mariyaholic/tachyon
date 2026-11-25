//! Extra names of hard-linked files (part of N03).
//!
//! `tachyon_files` keys a USN row by its file reference number, so it holds one name per file.
//! Windows keeps most of `System32`, `SysWOW64` and the rest of `\Windows` as hard links into
//! `\Windows\WinSxS`. The enumeration and the journal name one link per record, and when that
//! link sits in the excluded WinSxS tree the file was dropped, so `notepad.exe` could not be
//! found.
//!
//! A link row holds one more name of a file. Its key is a synthetic FRN: bit 47 set and a hash
//! of the parent FRN and the folded name below it. Real MFT record numbers stay far below 2^47,
//! so the key meets no real file, and its FTS rowid falls inside the volume's keyed range (bits
//! 0-47), so a volume wipe removes link rows with the rest. The schema is unchanged (D2).
//!
//! Link rows come from three places: a second record for the same file during the bulk load, a
//! listing pass over the trees in [`LINK_ROOTS`] after the load, and a listing of each folder
//! where the journal reports a hard link added or removed. A listing makes the folder's file
//! rows match the disk: it adds a link row for each file name with no row, and removes link rows
//! and file rows whose name is gone. Directory rows are left to the journal.

use std::collections::{HashMap, HashSet};

use rusqlite::{params, Connection, OptionalExtension, Transaction};

use tachyon_core::db::{delete_usn_fts, map_sqlite_err, put_usn_fts, resolve_frn_path, set_meta};
use tachyon_core::excludes::Excludes;
use tachyon_core::exit::Result;
use tachyon_core::fold;
use tachyon_core::paths::{join_child_path, FrnCache};

use crate::busy::retry_busy;
use crate::stat_pass::{DirLister, ListedEntry};

/// Marks a synthetic link FRN. Bits 0-46 hold the hash; bits 48-63 (the sequence) are zero.
pub const LINK_FLAG: i64 = 1 << 47;
const LINK_HASH_MASK: i64 = LINK_FLAG - 1;

/// Trees the listing pass covers after a load, as paths below the volume root. Windows builds
/// these from hard links into the excluded `\Windows\WinSxS`.
pub const LINK_ROOTS: [&str; 1] = [r"\Windows"];

/// `tachyon_meta` key of the listing pass progress (`partial` or `complete`).
pub fn links_key(volume_id: i64) -> String {
    format!("volume.{volume_id}.links")
}

/// Key of the link row for `name` in the folder `parent_frn`.
pub fn link_frn(parent_frn: i64, name: &str) -> i64 {
    // FNV-1a: stable across runs and builds, unlike the std hasher.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in parent_frn
        .to_le_bytes()
        .iter()
        .chain(fold::key(name).as_bytes())
    {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    (h as i64 & LINK_HASH_MASK) | LINK_FLAG
}

pub fn is_link_frn(frn: i64) -> bool {
    frn & !LINK_HASH_MASK == LINK_FLAG
}

/// Removes the link row for `name` in `parent_frn`, if there is one.
pub fn delete_link(tx: &Connection, volume_id: i64, parent_frn: i64, name: &str) -> Result<bool> {
    let frn = link_frn(parent_frn, name);
    let gone = tx
        .prepare_cached("DELETE FROM tachyon_files WHERE volume_id = ?1 AND frn = ?2")
        .and_then(|mut s| s.execute(params![volume_id, frn]))
        .map_err(map_sqlite_err)?;
    if gone > 0 {
        delete_usn_fts(tx, volume_id, frn)?;
    }
    Ok(gone > 0)
}

/// Writes a link row and its FTS row. `None` when the name is excluded.
#[allow(clippy::too_many_arguments)]
pub fn put_link(
    tx: &Connection,
    volume_id: i64,
    parent_frn: i64,
    parent_path: &str,
    parent_depth: i64,
    name: &str,
    size: Option<i64>,
    excludes: &Excludes,
    mount_len: usize,
) -> Result<Option<i64>> {
    let path = join_child_path(parent_path, name);
    let rel = path.get(mount_len..).unwrap_or(&path);
    if excludes.is_excluded(name, &path, rel) {
        return Ok(None);
    }
    let frn = link_frn(parent_frn, name);
    tx.prepare_cached(
        "INSERT INTO tachyon_files (volume_id, frn, parent_frn, name, depth, kind, size, mtime, attrs)
         VALUES (?1, ?2, ?3, ?4, ?5, 'file', ?6, NULL, 0)
         ON CONFLICT(volume_id, frn) DO UPDATE SET
           parent_frn = excluded.parent_frn, name = excluded.name, depth = excluded.depth,
           kind = 'file', size = excluded.size",
    )
    .and_then(|mut s| {
        s.execute(params![
            volume_id,
            frn,
            parent_frn,
            name,
            parent_depth + 1,
            size
        ])
    })
    .map_err(map_sqlite_err)?;
    put_usn_fts(tx, volume_id, frn, &fold::fts_name(name), &path)?;
    Ok(Some(frn))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LinkReport {
    pub dirs: usize,
    pub added: usize,
    pub removed: usize,
    pub cancelled: bool,
}

impl LinkReport {
    fn add(&mut self, (added, removed): (usize, usize)) {
        self.added += added;
        self.removed += removed;
    }
}

/// A folder to compare with the disk.
struct Folder<'a> {
    frn: i64,
    path: &'a str,
    depth: i64,
}

fn child_rows(
    conn: &Connection,
    volume_id: i64,
    dir_frn: i64,
) -> Result<Vec<(i64, String, String)>> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT frn, name, kind FROM tachyon_files INDEXED BY tachyon_files_parent
             WHERE volume_id = ?1 AND parent_frn = ?2",
        )
        .map_err(map_sqlite_err)?;
    let rows = stmt
        .query_map(params![volume_id, dir_frn], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .map_err(map_sqlite_err)?;
    let mut v = Vec::new();
    for r in rows {
        v.push(r.map_err(map_sqlite_err)?);
    }
    Ok(v)
}

/// Makes the file rows of one folder match `listed`, in one transaction. Returns
/// `(added, removed)`.
fn sync_folder(
    conn: &mut Connection,
    volume_id: i64,
    folder: &Folder<'_>,
    listed: &[ListedEntry],
    excludes: &Excludes,
    mount_len: usize,
) -> Result<(usize, usize)> {
    let on_disk: HashMap<String, &ListedEntry> =
        listed.iter().map(|e| (fold::key(&e.name), e)).collect();
    let rows = child_rows(conn, volume_id, folder.frn)?;
    let real_names: HashSet<String> = rows
        .iter()
        .filter(|r| !is_link_frn(r.0))
        .map(|r| fold::key(&r.1))
        .collect();
    let mut stale: Vec<i64> = Vec::new();
    let mut have: HashSet<String> = HashSet::new();
    for (frn, name, kind) in &rows {
        let key = fold::key(name);
        let present = on_disk.get(&key).is_some_and(|e| !e.is_dir);
        if is_link_frn(*frn) {
            if !present || real_names.contains(&key) {
                stale.push(*frn);
                continue;
            }
        } else if kind == "file" && !present {
            stale.push(*frn);
            continue;
        }
        have.insert(key);
    }
    let missing: Vec<&ListedEntry> = listed
        .iter()
        .filter(|e| !e.is_dir && !have.contains(&fold::key(&e.name)))
        .collect();
    if stale.is_empty() && missing.is_empty() {
        return Ok((0, 0));
    }
    let tx: Transaction<'_> = conn.transaction().map_err(map_sqlite_err)?;
    for frn in &stale {
        tx.prepare_cached("DELETE FROM tachyon_files WHERE volume_id = ?1 AND frn = ?2")
            .and_then(|mut s| s.execute(params![volume_id, frn]))
            .map_err(map_sqlite_err)?;
        delete_usn_fts(&tx, volume_id, *frn)?;
    }
    let mut added = 0;
    for e in &missing {
        if put_link(
            &tx,
            volume_id,
            folder.frn,
            folder.path,
            folder.depth,
            &e.name,
            Some(e.size),
            excludes,
            mount_len,
        )?
        .is_some()
        {
            added += 1;
        }
    }
    tx.commit().map_err(map_sqlite_err)?;
    Ok((added, stale.len()))
}

/// FRN of the indexed folder at `rel` (components separated by `\`) below the root.
fn find_folder(conn: &Connection, volume_id: i64, root_frn: i64, rel: &str) -> Result<Option<i64>> {
    let mut cur = root_frn;
    for comp in rel.split(['\\', '/']).filter(|c| !c.is_empty()) {
        let next: Option<i64> = conn
            .query_row(
                "SELECT frn FROM tachyon_files INDEXED BY tachyon_files_parent
                 WHERE volume_id = ?1 AND parent_frn = ?2 AND kind = 'dir'
                   AND name = ?3 COLLATE NOCASE LIMIT 1",
                params![volume_id, cur, comp],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_sqlite_err)?;
        let Some(n) = next else { return Ok(None) };
        cur = n;
    }
    Ok(Some(cur))
}

/// Lists every indexed folder below [`LINK_ROOTS`] and syncs its file rows. Progress lives in
/// [`links_key`]; a stopped pass stays `partial` and runs again on the next start.
pub fn link_pass(
    conn: &mut Connection,
    volume_id: i64,
    mount: &str,
    root_frn: i64,
    lister: &dyn DirLister,
    excludes: &Excludes,
    stop: &dyn Fn() -> bool,
) -> Result<LinkReport> {
    retry_busy(stop, || set_meta(conn, &links_key(volume_id), "partial"))?;
    let mount = mount.trim_end_matches(['\\', '/']);
    let mount_len = mount.len();
    let mut report = LinkReport::default();
    for root in LINK_ROOTS {
        let Some(top) = find_folder(conn, volume_id, root_frn, root)? else {
            continue;
        };
        let top_depth = root.split(['\\', '/']).filter(|c| !c.is_empty()).count() as i64;
        let mut stack: Vec<(i64, String, i64)> = vec![(top, format!("{mount}{root}"), top_depth)];
        while let Some((frn, path, depth)) = stack.pop() {
            if stop() {
                report.cancelled = true;
                return Ok(report);
            }
            for (child, name, kind) in child_rows(conn, volume_id, frn)? {
                if kind == "dir" {
                    stack.push((child, join_child_path(&path, &name), depth + 1));
                }
            }
            report.dirs += 1;
            let Some(listed) = lister.list(&path) else {
                continue;
            };
            let folder = Folder {
                frn,
                path: &path,
                depth,
            };
            report.add(retry_busy(stop, || {
                sync_folder(conn, volume_id, &folder, &listed, excludes, mount_len)
            })?);
        }
    }
    retry_busy(stop, || set_meta(conn, &links_key(volume_id), "complete"))?;
    Ok(report)
}

/// Syncs the folders in `dirs` (FRNs from a journal batch). Folders without a row are skipped.
#[allow(clippy::too_many_arguments)]
pub fn sync_folders(
    conn: &mut Connection,
    volume_id: i64,
    mount: &str,
    root_frn: i64,
    dirs: &[i64],
    lister: &dyn DirLister,
    excludes: &Excludes,
    stop: &dyn Fn() -> bool,
) -> Result<LinkReport> {
    let mount_len = mount.trim_end_matches(['\\', '/']).len();
    let mut cache = FrnCache::default();
    let mut report = LinkReport::default();
    for &frn in dirs {
        if stop() {
            report.cancelled = true;
            break;
        }
        let depth = if frn == root_frn {
            0
        } else {
            let d: Option<i64> = conn
                .query_row(
                    "SELECT depth FROM tachyon_files WHERE volume_id = ?1 AND frn = ?2 AND kind = 'dir'",
                    params![volume_id, frn],
                    |r| r.get(0),
                )
                .optional()
                .map_err(map_sqlite_err)?;
            let Some(d) = d else { continue };
            d
        };
        let path = resolve_frn_path(conn, &mut cache, volume_id, frn, mount, Some(root_frn))?;
        report.dirs += 1;
        let Some(listed) = lister.list(&path) else {
            continue;
        };
        let folder = Folder {
            frn,
            path: &path,
            depth,
        };
        report.add(retry_busy(stop, || {
            sync_folder(conn, volume_id, &folder, &listed, excludes, mount_len)
        })?);
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap as Map;
    use tachyon_core::db::{open_writer, upsert_volume};

    struct Disk(Map<String, Vec<ListedEntry>>);

    impl DirLister for Disk {
        fn list(&self, dir: &str) -> Option<Vec<ListedEntry>> {
            self.0.get(dir).cloned()
        }
    }

    fn file(name: &str, size: i64) -> ListedEntry {
        ListedEntry {
            name: name.into(),
            is_dir: false,
            size,
        }
    }

    fn dir(name: &str) -> ListedEntry {
        ListedEntry {
            name: name.into(),
            is_dir: true,
            size: 0,
        }
    }

    fn setup(label: &str) -> (std::path::PathBuf, Connection, i64) {
        let dir =
            std::env::temp_dir().join(format!("tachyon-links-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let conn = open_writer(&dir.join("sugu.sqlite"), 2_000).unwrap();
        tachyon_core::db::migrations::migrate_0001(&conn).unwrap();
        let vol = upsert_volume(&conn, r"C:\", Some(1), "usn", Some(1), Some(5), "idle").unwrap();
        // C:\Windows (10) > System32 (11) > a.dll (100, the real row)
        for (frn, parent, name, depth, kind) in [
            (10, 5, "Windows", 1, "dir"),
            (11, 10, "System32", 2, "dir"),
            (100, 11, "a.dll", 3, "file"),
        ] {
            conn.execute(
                "INSERT INTO tachyon_files (volume_id, frn, parent_frn, name, depth, kind)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![vol, frn, parent, name, depth, kind],
            )
            .unwrap();
        }
        (dir, conn, vol)
    }

    fn names(conn: &Connection, vol: i64, parent: i64) -> Vec<String> {
        let mut v: Vec<String> = child_rows(conn, vol, parent)
            .unwrap()
            .into_iter()
            .map(|r| r.1)
            .collect();
        v.sort();
        v
    }

    fn fts_hits(conn: &Connection, term: &str) -> Vec<String> {
        let mut stmt = conn
            .prepare("SELECT path FROM tachyon_fts WHERE tachyon_fts MATCH ?1 ORDER BY path")
            .unwrap();
        stmt.query_map([term], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    }

    #[test]
    fn link_keys_are_stable_flagged_and_case_blind() {
        let a = link_frn(11, "Notepad.exe");
        assert_eq!(a, link_frn(11, "notepad.EXE"));
        assert_ne!(a, link_frn(12, "notepad.exe"));
        assert!(is_link_frn(a));
        assert!(a > 0 && a < 1 << 48);
        assert!(!is_link_frn(0x0005_0000_0000_1234));
        assert!(!is_link_frn(100));
    }

    #[test]
    fn the_pass_adds_names_the_index_lacks_and_drops_names_the_disk_lacks() {
        let (tmp, mut conn, vol) = setup("pass");
        let disk = Disk(Map::from([
            (
                r"C:\Windows".to_string(),
                vec![dir("System32"), file("notepad.exe", 7)],
            ),
            (
                r"C:\Windows\System32".to_string(),
                vec![file("a.dll", 1), file("notepad.exe", 7), file("cmd.exe", 9)],
            ),
        ]));
        let rep = link_pass(
            &mut conn,
            vol,
            r"C:\",
            5,
            &disk,
            &Excludes::default(),
            &|| false,
        )
        .unwrap();
        assert_eq!((rep.dirs, rep.added, rep.removed), (2, 3, 0));
        assert_eq!(names(&conn, vol, 11), ["a.dll", "cmd.exe", "notepad.exe"]);
        assert_eq!(
            fts_hits(&conn, "notepad"),
            [
                r"C:\Windows\System32\notepad.exe",
                r"C:\Windows\notepad.exe"
            ]
        );
        let depth: i64 = conn
            .query_row(
                "SELECT depth FROM tachyon_files WHERE volume_id = ?1 AND frn = ?2",
                params![vol, link_frn(11, "cmd.exe")],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(depth, 3);
        assert_eq!(
            tachyon_core::db::get_meta(&conn, &links_key(vol))
                .unwrap()
                .as_deref(),
            Some("complete")
        );

        // cmd.exe and the real a.dll are gone from the disk
        let disk = Disk(Map::from([(
            r"C:\Windows\System32".to_string(),
            vec![file("notepad.exe", 7)],
        )]));
        let rep = sync_folders(
            &mut conn,
            vol,
            r"C:\",
            5,
            &[11, 999],
            &disk,
            &Excludes::default(),
            &|| false,
        )
        .unwrap();
        assert_eq!((rep.dirs, rep.added, rep.removed), (1, 0, 2));
        assert_eq!(names(&conn, vol, 11), ["notepad.exe"]);
        assert!(fts_hits(&conn, "cmd").is_empty());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_real_row_replaces_the_link_row_of_the_same_name() {
        let (tmp, mut conn, vol) = setup("dedupe");
        let tx = conn.transaction().unwrap();
        put_link(
            &tx,
            vol,
            11,
            r"C:\Windows\System32",
            2,
            "A.DLL",
            Some(1),
            &Excludes::default(),
            2,
        )
        .unwrap();
        tx.commit().unwrap();
        assert_eq!(names(&conn, vol, 11), ["A.DLL", "a.dll"]);
        let disk = Disk(Map::from([(
            r"C:\Windows\System32".to_string(),
            vec![file("a.dll", 1)],
        )]));
        let rep = sync_folders(
            &mut conn,
            vol,
            r"C:\",
            5,
            &[11],
            &disk,
            &Excludes::default(),
            &|| false,
        )
        .unwrap();
        assert_eq!(rep.removed, 1);
        assert_eq!(names(&conn, vol, 11), ["a.dll"]);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn excluded_names_get_no_link_row_and_a_stopped_pass_stays_partial() {
        let (tmp, mut conn, vol) = setup("excl");
        let disk = Disk(Map::from([(
            r"C:\Windows\System32".to_string(),
            vec![file("skip.tmp", 1), file("keep.dll", 2)],
        )]));
        let ex = Excludes::new(vec!["*.tmp".into()], true);
        sync_folders(&mut conn, vol, r"C:\", 5, &[11], &disk, &ex, &|| false).unwrap();
        assert_eq!(names(&conn, vol, 11), ["keep.dll"]);
        let rep = link_pass(&mut conn, vol, r"C:\", 5, &disk, &ex, &|| true).unwrap();
        assert!(rep.cancelled);
        assert_eq!(
            tachyon_core::db::get_meta(&conn, &links_key(vol))
                .unwrap()
                .as_deref(),
            Some("partial")
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
