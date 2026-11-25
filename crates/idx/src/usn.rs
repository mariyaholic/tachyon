//! NTFS USN journal v2 record parser, idempotent batch applier, and filesystem guards.

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::collections::BTreeSet;

use tachyon_core::db::{
    delete_usn_fts, map_sqlite_err, put_usn_fts, record_event, resolve_frn_path,
};
use tachyon_core::excludes::Excludes;
use tachyon_core::exit::{Error, Result};
use tachyon_core::fold;
use tachyon_core::paths::FrnCache;

use crate::links;

pub const USN_REASON_DATA_OVERWRITE: u32 = 0x0000_0001;
pub const USN_REASON_DATA_EXTEND: u32 = 0x0000_0002;
pub const USN_REASON_DATA_TRUNCATION: u32 = 0x0000_0004;
pub const USN_REASON_FILE_CREATE: u32 = 0x0000_0100;
pub const USN_REASON_FILE_DELETE: u32 = 0x0000_0200;
pub const USN_REASON_RENAME_OLD_NAME: u32 = 0x0000_1000;
pub const USN_REASON_RENAME_NEW_NAME: u32 = 0x0000_2000;
pub const USN_REASON_HARD_LINK_CHANGE: u32 = 0x0001_0000;
pub const USN_REASON_JOURNAL_DELETE: u32 = 0x0004_0000;
pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
pub const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsnRecord {
    pub usn: i64,
    pub frn: i64,
    pub parent_frn: i64,
    pub reason: u32,
    pub attrs: u32,
    pub name: String,
    pub timestamp: Option<i64>,
}

/// Verifies that the target volume filesystem supports NTFS USN journals.
/// Refuses non-NTFS volumes (`exFAT`, `FAT32`, etc.) with `Exit::Refused` (4).
pub fn validate_usn_filesystem(filesystem_name: &str) -> Result<()> {
    if filesystem_name.trim().eq_ignore_ascii_case("ntfs") {
        Ok(())
    } else {
        Err(Error::Refused(format!(
            "usn unsupported on '{filesystem_name}' volume; use walk mode instead"
        )))
    }
}

/// Parses raw `USN_RECORD_V2` structs from a Win32 `FSCTL_ENUM_USN_DATA` /
/// `FSCTL_READ_USN_JOURNAL` buffer (excluding the leading 8-byte next-USN header).
pub fn parse_usn_records(buf: &[u8]) -> Result<Vec<UsnRecord>> {
    let mut out = Vec::new();
    let mut offset = 0usize;

    while offset + 60 <= buf.len() {
        let rec_len = u32::from_le_bytes([
            buf[offset],
            buf[offset + 1],
            buf[offset + 2],
            buf[offset + 3],
        ]) as usize;
        if rec_len < 60 || offset + rec_len > buf.len() {
            return Err(Error::Io {
                context: "parse USN_RECORD_V2 buffer",
                source: std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("invalid USN record length {rec_len} at offset {offset}"),
                ),
            });
        }

        let major = u16::from_le_bytes([buf[offset + 4], buf[offset + 5]]);
        if major != 2 {
            offset += rec_len;
            continue;
        }

        let frn = i64::from_le_bytes(buf[offset + 8..offset + 16].try_into().unwrap());
        let parent_frn = i64::from_le_bytes(buf[offset + 16..offset + 24].try_into().unwrap());
        let usn = i64::from_le_bytes(buf[offset + 24..offset + 32].try_into().unwrap());
        let raw_ts = i64::from_le_bytes(buf[offset + 32..offset + 40].try_into().unwrap());
        let reason = u32::from_le_bytes(buf[offset + 40..offset + 44].try_into().unwrap());
        let attrs = u32::from_le_bytes(buf[offset + 52..offset + 56].try_into().unwrap());
        let name_len = u16::from_le_bytes([buf[offset + 56], buf[offset + 57]]) as usize;
        let name_off = u16::from_le_bytes([buf[offset + 58], buf[offset + 59]]) as usize;

        if name_off + name_len > rec_len || !name_len.is_multiple_of(2) {
            return Err(Error::Io {
                context: "parse USN_RECORD_V2 filename",
                source: std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "USN filename slice extends past record length",
                ),
            });
        }

        let name_bytes = &buf[offset + name_off..offset + name_off + name_len];
        let utf16: Vec<u16> = name_bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        let name = String::from_utf16_lossy(&utf16);

        out.push(UsnRecord {
            usn,
            frn,
            parent_frn,
            reason,
            attrs,
            name,
            timestamp: filetime_to_unix(raw_ts),
        });

        offset += rec_len;
    }

    Ok(out)
}

fn filetime_to_unix(ft: i64) -> Option<i64> {
    const WINDOWS_EPOCH_DIFF_100NS: i64 = 116_444_736_000_000_000;
    if ft > WINDOWS_EPOCH_DIFF_100NS {
        Some((ft - WINDOWS_EPOCH_DIFF_100NS) / 10_000_000)
    } else {
        None
    }
}

/// Checks stored `journal_id` against live volume `journal_id`. When mismatched,
/// wipes that volume's stale rows ONCE, updates `journal_id`, resets `next_usn = 0`,
/// and records one `journal_reset` event in `tachyon_events`. Returns `true` if rebuilt.
pub fn reconcile_journal_id(
    conn: &mut Connection,
    volume_id: i64,
    live_journal_id: i64,
    now: i64,
) -> Result<bool> {
    let stored: Option<i64> = conn
        .query_row(
            "SELECT journal_id FROM tachyon_volumes WHERE id = ?1",
            [volume_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(map_sqlite_err)?
        .flatten();

    if stored == Some(live_journal_id) {
        return Ok(false);
    }

    let tx = conn.transaction().map_err(map_sqlite_err)?;
    tachyon_core::db::wipe_volume_rows(&tx, volume_id)?;
    tx.execute(
        "UPDATE tachyon_volumes
         SET journal_id = ?1, next_usn = 0, state = 'idle', indexed_at = ?2
         WHERE id = ?3",
        params![live_journal_id, now, volume_id],
    )
    .map_err(map_sqlite_err)?;
    tx.commit().map_err(map_sqlite_err)?;

    record_event(
        conn,
        now,
        Some(volume_id),
        "journal_reset",
        &format!("journal_id changed from {stored:?} to {live_journal_id}"),
    )?;
    Ok(true)
}

/// Extra inputs for [`apply_usn_batch_with`].
#[derive(Debug, Clone, Default)]
pub struct BatchOptions {
    pub excludes: Excludes,
}

/// A directory that arrived by rename or move and has no row yet: its subtree was never indexed
/// (moved in from an excluded or unindexed area), so the caller walks it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtreeWalk {
    pub frn: i64,
    pub path: String,
    pub depth: i64,
}

/// Work the batch leaves for the caller.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BatchOutcome {
    /// Files whose size is unknown or changed (create, extend, truncate, overwrite).
    pub size_refresh: Vec<i64>,
    pub subtree_walks: Vec<SubtreeWalk>,
    /// Folders whose file names the caller lists again: a hard link was added or removed there,
    /// or a file changed through a name other than the one its row holds (see `links`).
    pub link_dirs: Vec<i64>,
}

/// Applies a batch of USN records inside one transaction, only updating `next_usn`
/// upon commit so crashes replay idempotently without losing records.
pub fn apply_usn_batch(
    conn: &mut Connection,
    volume_id: i64,
    mount: &str,
    root_frn: Option<i64>,
    records: &[UsnRecord],
    next_usn: i64,
    now: i64,
) -> Result<BatchOutcome> {
    apply_usn_batch_with(
        conn,
        volume_id,
        mount,
        root_frn,
        records,
        next_usn,
        now,
        &BatchOptions::default(),
    )
}

/// Removes `frn` and every descendant from both tables.
///
/// The recursive step is written `sub CROSS JOIN tachyon_files`: CROSS JOIN fixes `sub` as the
/// outer loop, so each step searches the parent index on (volume_id, parent_frn). With a plain
/// JOIN, SQLite put `tachyon_files` outside and searched on volume_id alone, scanning the whole
/// volume's index at every level for every deleted file.
fn delete_subtree(tx: &Transaction<'_>, volume_id: i64, frn: i64) -> Result<()> {
    let descendants: Vec<i64> = {
        let mut stmt = tx
            .prepare(
                "WITH RECURSIVE sub(frn) AS (
                   SELECT ?2
                   UNION ALL
                   SELECT f.frn FROM sub s
                   CROSS JOIN tachyon_files f INDEXED BY tachyon_files_parent
                   WHERE f.volume_id = ?1 AND f.parent_frn = s.frn
                 )
                 SELECT frn FROM sub",
            )
            .map_err(map_sqlite_err)?;
        let rows = stmt
            .query_map(params![volume_id, frn], |r| r.get::<_, i64>(0))
            .map_err(map_sqlite_err)?;
        let mut list = Vec::new();
        for r in rows {
            list.push(r.map_err(map_sqlite_err)?);
        }
        list
    };
    for victim in descendants {
        delete_usn_fts(tx, volume_id, victim)?;
        tx.execute(
            "DELETE FROM tachyon_files WHERE volume_id = ?1 AND frn = ?2",
            params![volume_id, victim],
        )
        .map_err(map_sqlite_err)?;
    }
    Ok(())
}

/// `(parent_frn, name)` of a row.
fn row_place(tx: &Transaction<'_>, volume_id: i64, frn: i64) -> Result<Option<(i64, String)>> {
    tx.query_row(
        "SELECT parent_frn, name FROM tachyon_files WHERE volume_id = ?1 AND frn = ?2",
        params![volume_id, frn],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
    .map_err(map_sqlite_err)
}

fn row_depth(tx: &Transaction<'_>, volume_id: i64, frn: i64) -> Result<Option<i64>> {
    tx.query_row(
        "SELECT depth FROM tachyon_files WHERE volume_id = ?1 AND frn = ?2",
        params![volume_id, frn],
        |r| r.get(0),
    )
    .optional()
    .map_err(map_sqlite_err)
}

/// Like [`apply_usn_batch`] with exclusion rules. `depth` is the parent's depth plus one.
/// Records whose parent is not indexed (an excluded or never-indexed folder) are dropped.
#[allow(clippy::too_many_arguments)]
pub fn apply_usn_batch_with(
    conn: &mut Connection,
    volume_id: i64,
    mount: &str,
    root_frn: Option<i64>,
    records: &[UsnRecord],
    next_usn: i64,
    now: i64,
    options: &BatchOptions,
) -> Result<BatchOutcome> {
    let tx = conn.transaction().map_err(map_sqlite_err)?;
    let mut cache = FrnCache::default();
    let mut moved_dirs: BTreeSet<i64> = BTreeSet::new();
    let mut size_refresh: BTreeSet<i64> = BTreeSet::new();
    let mut subtree_walks: Vec<SubtreeWalk> = Vec::new();
    let mut link_dirs: BTreeSet<i64> = BTreeSet::new();
    let mut link_renames: BTreeSet<i64> = BTreeSet::new();
    let mount_len = mount.trim_end_matches(['\\', '/']).len();

    for rec in records {
        if (rec.reason & USN_REASON_FILE_DELETE) != 0 {
            delete_subtree(&tx, volume_id, rec.frn)?;
            links::delete_link(&tx, volume_id, rec.parent_frn, &rec.name)?;
            cache.invalidate_volume(volume_id);
            size_refresh.remove(&rec.frn);
            continue;
        }
        if root_frn == Some(rec.frn) {
            continue;
        }

        let parent_depth = if root_frn == Some(rec.parent_frn) {
            Some(0)
        } else {
            row_depth(&tx, volume_id, rec.parent_frn)?
        };
        // A file with several names gets records under each of them. The row holds one name;
        // a record under another name must not move or delete it. `other_name` is true when the
        // record names something other than the row's (parent, name).
        let place = row_place(&tx, volume_id, rec.frn)?;
        let other_name = place.as_ref().is_some_and(|(parent, name)| {
            *parent != rec.parent_frn || fold::key(name) != fold::key(&rec.name)
        });

        if (rec.reason & USN_REASON_HARD_LINK_CHANGE) != 0 {
            // A name was added or removed; the record does not say which. The folder listing
            // settles it.
            if parent_depth.is_some() {
                link_dirs.insert(rec.parent_frn);
            }
            continue;
        }
        if (rec.reason & USN_REASON_RENAME_OLD_NAME) != 0
            && (rec.reason & USN_REASON_RENAME_NEW_NAME) == 0
        {
            // The old half of a rename. When it names a link rather than the row, the new half
            // renames that link, not the row.
            if other_name {
                links::delete_link(&tx, volume_id, rec.parent_frn, &rec.name)?;
                link_renames.insert(rec.frn);
            }
            continue;
        }
        let renamed = (rec.reason & USN_REASON_RENAME_NEW_NAME) != 0;
        let data_changed = rec.reason
            & (USN_REASON_DATA_OVERWRITE | USN_REASON_DATA_EXTEND | USN_REASON_DATA_TRUNCATION)
            != 0;
        if other_name && (!renamed || link_renames.contains(&rec.frn)) {
            if parent_depth.is_some() {
                link_dirs.insert(rec.parent_frn);
            }
            if data_changed {
                size_refresh.insert(rec.frn);
            }
            continue;
        }

        let Some(parent_depth) = parent_depth else {
            // Parent is excluded or was never indexed; whatever is below it stays out too.
            delete_subtree(&tx, volume_id, rec.frn)?;
            continue;
        };

        let kind = if (rec.attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 {
            "dir"
        } else if (rec.attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            "link"
        } else {
            "file"
        };
        let existing = row_depth(&tx, volume_id, rec.frn)?;

        tx.execute(
            "INSERT INTO tachyon_files (volume_id, frn, parent_frn, name, depth, kind, size, mtime, attrs)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, ?8)
             ON CONFLICT(volume_id, frn) DO UPDATE SET
               parent_frn = excluded.parent_frn,
               name = excluded.name,
               depth = excluded.depth,
               kind = excluded.kind,
               mtime = COALESCE(excluded.mtime, tachyon_files.mtime),
               attrs = excluded.attrs",
            params![
                volume_id,
                rec.frn,
                rec.parent_frn,
                rec.name,
                parent_depth + 1,
                kind,
                rec.timestamp,
                rec.attrs as i64
            ],
        )
        .map_err(map_sqlite_err)?;
        // The row now holds this name; a link row for it would list the file twice.
        links::delete_link(&tx, volume_id, rec.parent_frn, &rec.name)?;

        if existing.is_some() && kind == "dir" {
            cache.invalidate_volume(volume_id);
        }
        let full_path = resolve_frn_path(&tx, &mut cache, volume_id, rec.frn, mount, root_frn)?;
        let rel = full_path.get(mount_len..).unwrap_or(&full_path);
        if options.excludes.is_excluded(&rec.name, &full_path, rel) {
            delete_subtree(&tx, volume_id, rec.frn)?;
            cache.invalidate_volume(volume_id);
            continue;
        }

        put_usn_fts(
            &tx,
            volume_id,
            rec.frn,
            &fold::fts_name(&rec.name),
            &full_path,
        )?;

        if kind == "dir" && renamed {
            moved_dirs.insert(rec.frn);
            if existing.is_none() {
                subtree_walks.push(SubtreeWalk {
                    frn: rec.frn,
                    path: full_path.clone(),
                    depth: parent_depth + 1,
                });
            }
        }
        if kind == "file" && (existing.is_none() || data_changed) {
            size_refresh.insert(rec.frn);
        }
    }

    // Recompute paths and depths for all descendants of renamed/moved directories.
    for dir_frn in moved_dirs {
        cache.invalidate_volume(volume_id);
        let Some(dir_depth) = row_depth(&tx, volume_id, dir_frn)? else {
            continue;
        };
        let descendants: Vec<(i64, String, i64)> = {
            let mut stmt = tx
                .prepare(
                    "WITH RECURSIVE sub(frn, lvl) AS (
                       SELECT frn, 1 FROM tachyon_files INDEXED BY tachyon_files_parent
                       WHERE volume_id = ?1 AND parent_frn = ?2
                       UNION ALL
                       SELECT f.frn, s.lvl + 1 FROM sub s
                       CROSS JOIN tachyon_files f INDEXED BY tachyon_files_parent
                       WHERE f.volume_id = ?1 AND f.parent_frn = s.frn
                     )
                     SELECT f.frn, f.name, s.lvl
                     FROM sub s
                     CROSS JOIN tachyon_files f
                     WHERE f.volume_id = ?1 AND f.frn = s.frn",
                )
                .map_err(map_sqlite_err)?;
            let rows = stmt
                .query_map(params![volume_id, dir_frn], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                })
                .map_err(map_sqlite_err)?;
            let mut items = Vec::new();
            for r in rows {
                items.push(r.map_err(map_sqlite_err)?);
            }
            items
        };

        for (child_frn, child_name, lvl) in descendants {
            let new_path =
                resolve_frn_path(&tx, &mut cache, volume_id, child_frn, mount, root_frn)?;
            tx.execute(
                "UPDATE tachyon_files SET depth = ?3 WHERE volume_id = ?1 AND frn = ?2",
                params![volume_id, child_frn, dir_depth + lvl],
            )
            .map_err(map_sqlite_err)?;
            put_usn_fts(
                &tx,
                volume_id,
                child_frn,
                &fold::fts_name(&child_name),
                &new_path,
            )?;
        }
    }

    // Advance next_usn only as the final statement before commit.
    tx.execute(
        "UPDATE tachyon_volumes
         SET next_usn = ?1, indexed_at = ?2, state = 'idle'
         WHERE id = ?3",
        params![next_usn, now, volume_id],
    )
    .map_err(map_sqlite_err)?;

    tx.commit().map_err(map_sqlite_err)?;
    Ok(BatchOutcome {
        size_refresh: size_refresh.into_iter().collect(),
        subtree_walks,
        link_dirs: link_dirs.into_iter().collect(),
    })
}

#[cfg(windows)]
pub fn probe_volume_usn(mount: &str) -> Option<bool> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };

    let drive = mount.trim_end_matches(['\\', '/']);
    let dev_path = format!(r"\\.\{drive}");
    let wide: Vec<u16> = OsString::from(dev_path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0x8000_0000, // GENERIC_READ
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null_mut(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Some(false);
    }
    unsafe {
        CloseHandle(handle);
    }
    Some(true)
}

#[cfg(not(windows))]
pub fn probe_volume_usn(_mount: &str) -> Option<bool> {
    Some(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tachyon_core::db::{open_writer, upsert_volume};

    fn rec(frn: i64, parent: i64, reason: u32, attrs: u32, name: &str) -> UsnRecord {
        UsnRecord {
            usn: frn * 8,
            frn,
            parent_frn: parent,
            reason,
            attrs,
            name: name.to_string(),
            timestamp: Some(1_700_000_000),
        }
    }

    fn setup(label: &str) -> (std::path::PathBuf, Connection, i64) {
        let dir = std::env::temp_dir().join(format!("tachyon-usn-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let conn = open_writer(&dir.join("sugu.sqlite"), 2000).unwrap();
        let vol = upsert_volume(&conn, r"C:\", Some(1), "usn", Some(1), Some(5), "idle").unwrap();
        (dir, conn, vol)
    }

    fn depth_of(conn: &Connection, vol: i64, frn: i64) -> i64 {
        conn.query_row(
            "SELECT depth FROM tachyon_files WHERE volume_id=?1 AND frn=?2",
            params![vol, frn],
            |r| r.get(0),
        )
        .unwrap()
    }

    /// Reads the FTS row by its keyed rowid only, so every test that checks a path also checks
    /// that the journal path wrote the rowid `usn_fts_rowid` gives.
    fn fts_path(conn: &Connection, vol: i64, frn: i64) -> Option<String> {
        conn.query_row(
            "SELECT path FROM tachyon_fts WHERE rowid = ?1 AND volume_id = ?2 AND frn = ?3",
            params![tachyon_core::db::usn_fts_rowid(vol, frn), vol, frn],
            |r| r.get(0),
        )
        .optional()
        .unwrap()
    }

    #[test]
    fn depth_follows_parent_depth() {
        let (dir, mut conn, vol) = setup("depth");
        let c = USN_REASON_FILE_CREATE;
        let batch = [
            rec(10, 5, c, FILE_ATTRIBUTE_DIRECTORY, "a"),
            rec(11, 10, c, FILE_ATTRIBUTE_DIRECTORY, "b"),
            rec(12, 11, c, 0, "deep.txt"),
        ];
        apply_usn_batch(&mut conn, vol, r"C:\", Some(5), &batch, 100, 1).unwrap();
        assert_eq!(depth_of(&conn, vol, 10), 1);
        assert_eq!(depth_of(&conn, vol, 11), 2);
        assert_eq!(depth_of(&conn, vol, 12), 3);
        assert_eq!(fts_path(&conn, vol, 12).unwrap(), r"C:\a\b\deep.txt");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn moving_a_directory_updates_descendant_depth_and_paths() {
        let (dir, mut conn, vol) = setup("move");
        let c = USN_REASON_FILE_CREATE;
        let d = FILE_ATTRIBUTE_DIRECTORY;
        let batch = [
            rec(10, 5, c, d, "a"),
            rec(11, 5, c, d, "x"),
            rec(12, 11, c, d, "inner"),
            rec(13, 12, c, 0, "f.txt"),
        ];
        apply_usn_batch(&mut conn, vol, r"C:\", Some(5), &batch, 100, 1).unwrap();
        // move x under a
        let mv = [rec(11, 10, USN_REASON_RENAME_NEW_NAME, d, "x")];
        let out = apply_usn_batch(&mut conn, vol, r"C:\", Some(5), &mv, 200, 2).unwrap();
        assert!(out.subtree_walks.is_empty(), "x already had a row");
        assert_eq!(depth_of(&conn, vol, 11), 2);
        assert_eq!(depth_of(&conn, vol, 12), 3);
        assert_eq!(depth_of(&conn, vol, 13), 4);
        assert_eq!(fts_path(&conn, vol, 13).unwrap(), r"C:\a\x\inner\f.txt");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn excluded_entries_and_their_subtrees_never_stay() {
        let (dir, mut conn, vol) = setup("excl");
        let opts = BatchOptions {
            excludes: Excludes::new(vec!["build".to_string()], true),
        };
        let c = USN_REASON_FILE_CREATE;
        let d = FILE_ATTRIBUTE_DIRECTORY;
        let batch = [
            rec(10, 5, c, d, "proj"),
            rec(11, 10, c, d, "node_modules"),
            rec(12, 11, c, 0, "dep.js"),
            rec(13, 10, c, d, "build"),
            rec(14, 13, c, 0, "out.o"),
            rec(15, 10, c, 0, "main.rs"),
        ];
        apply_usn_batch_with(&mut conn, vol, r"C:\", Some(5), &batch, 100, 1, &opts).unwrap();
        let names: Vec<String> = conn
            .prepare("SELECT name FROM tachyon_files ORDER BY frn")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(names, vec!["proj", "main.rs"]);
        let fts: i64 = conn
            .query_row("SELECT COUNT(*) FROM tachyon_fts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fts, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_record_under_a_second_name_keeps_the_row_and_asks_for_a_listing() {
        let (dir, mut conn, vol) = setup("links");
        let opts = BatchOptions {
            excludes: Excludes::new(vec![], true),
        };
        let (c, d) = (USN_REASON_FILE_CREATE, FILE_ATTRIBUTE_DIRECTORY);
        // C:\Windows (10) > System32 (11) > notepad.exe (100); WinSxS (12) is excluded
        let setup_batch = [
            rec(10, 5, c, d, "Windows"),
            rec(11, 10, c, d, "System32"),
            rec(12, 10, c, d, "WinSxS"),
            rec(100, 11, c, 0, "notepad.exe"),
        ];
        apply_usn_batch_with(&mut conn, vol, r"C:\", Some(5), &setup_batch, 1, 1, &opts).unwrap();
        assert_eq!(
            fts_path(&conn, vol, 100).as_deref(),
            Some(r"C:\Windows\System32\notepad.exe")
        );

        // A servicing write through the WinSxS name, then a new link in System32 and one in an
        // unindexed folder.
        let batch = [
            rec(100, 12, USN_REASON_DATA_OVERWRITE, 0, "notepad.exe"),
            rec(100, 10, USN_REASON_HARD_LINK_CHANGE, 0, "notepad.exe"),
            rec(100, 12, USN_REASON_HARD_LINK_CHANGE, 0, "n2.exe"),
        ];
        let out =
            apply_usn_batch_with(&mut conn, vol, r"C:\", Some(5), &batch, 2, 2, &opts).unwrap();
        assert_eq!(
            fts_path(&conn, vol, 100).as_deref(),
            Some(r"C:\Windows\System32\notepad.exe")
        );
        assert_eq!(out.link_dirs, vec![10]);
        assert_eq!(out.size_refresh, vec![100]);

        // Renaming the WinSxS name leaves the row alone; renaming the row's own name moves it.
        let batch = [
            rec(100, 12, USN_REASON_RENAME_OLD_NAME, 0, "notepad.exe"),
            rec(100, 12, USN_REASON_RENAME_NEW_NAME, 0, "old.exe"),
        ];
        apply_usn_batch_with(&mut conn, vol, r"C:\", Some(5), &batch, 3, 3, &opts).unwrap();
        assert_eq!(
            fts_path(&conn, vol, 100).as_deref(),
            Some(r"C:\Windows\System32\notepad.exe")
        );
        let batch = [
            rec(100, 11, USN_REASON_RENAME_OLD_NAME, 0, "notepad.exe"),
            rec(100, 11, USN_REASON_RENAME_NEW_NAME, 0, "notepad2.exe"),
        ];
        apply_usn_batch_with(&mut conn, vol, r"C:\", Some(5), &batch, 4, 4, &opts).unwrap();
        assert_eq!(
            fts_path(&conn, vol, 100).as_deref(),
            Some(r"C:\Windows\System32\notepad2.exe")
        );

        // A row taking a name drops the link row of that name; the file's delete drops both.
        let tx = conn.transaction().unwrap();
        crate::links::put_link(
            &tx,
            vol,
            10,
            r"C:\Windows",
            1,
            "notepad.exe",
            None,
            &opts.excludes,
            2,
        )
        .unwrap();
        crate::links::put_link(
            &tx,
            vol,
            11,
            r"C:\Windows\System32",
            2,
            "calc.exe",
            None,
            &opts.excludes,
            2,
        )
        .unwrap();
        tx.commit().unwrap();
        apply_usn_batch_with(
            &mut conn,
            vol,
            r"C:\",
            Some(5),
            &[rec(200, 11, c, 0, "calc.exe")],
            5,
            5,
            &opts,
        )
        .unwrap();
        let link = crate::links::link_frn(11, "calc.exe");
        assert_eq!(fts_path(&conn, vol, link), None);
        apply_usn_batch_with(
            &mut conn,
            vol,
            r"C:\",
            Some(5),
            &[rec(100, 10, USN_REASON_FILE_DELETE, 0, "notepad.exe")],
            6,
            6,
            &opts,
        )
        .unwrap();
        let left: Vec<String> = conn
            .prepare("SELECT name FROM tachyon_files WHERE kind = 'file' ORDER BY name")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(left, ["calc.exe"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn records_below_unknown_parents_are_dropped() {
        let (dir, mut conn, vol) = setup("orphan");
        let batch = [rec(50, 999, USN_REASON_FILE_CREATE, 0, "orphan.txt")];
        let out = apply_usn_batch(&mut conn, vol, r"C:\", Some(5), &batch, 10, 1).unwrap();
        assert!(out.size_refresh.is_empty());
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM tachyon_files", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn directory_moved_in_from_outside_requests_a_subtree_walk() {
        let (dir, mut conn, vol) = setup("movein");
        let d = FILE_ATTRIBUTE_DIRECTORY;
        let batch = [rec(10, 5, USN_REASON_RENAME_NEW_NAME, d, "arrived")];
        let out = apply_usn_batch(&mut conn, vol, r"C:\", Some(5), &batch, 10, 1).unwrap();
        assert_eq!(
            out.subtree_walks,
            vec![SubtreeWalk {
                frn: 10,
                path: r"C:\arrived".to_string(),
                depth: 1
            }]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn data_changes_queue_size_refresh_and_fts_names_are_the_search_form() {
        let (dir, mut conn, vol) = setup("sizes");
        let batch = [rec(10, 5, USN_REASON_FILE_CREATE, 0, "Cafe\u{301}.txt")];
        let out = apply_usn_batch(&mut conn, vol, r"C:\", Some(5), &batch, 10, 1).unwrap();
        assert_eq!(out.size_refresh, vec![10]);
        let fts_name: String = conn
            .query_row("SELECT name FROM tachyon_fts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            fts_name, "cafe.txt",
            "FTS holds the search form (fold::fts_name)"
        );
        let file_name: String = conn
            .query_row("SELECT name FROM tachyon_files", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            file_name, "Cafe\u{301}.txt",
            "display name keeps the original"
        );

        let ext = [rec(10, 5, USN_REASON_DATA_EXTEND, 0, "Cafe\u{301}.txt")];
        let out = apply_usn_batch(&mut conn, vol, r"C:\", Some(5), &ext, 20, 2).unwrap();
        assert_eq!(out.size_refresh, vec![10]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
