//! NTFS USN journal v2 record parser, idempotent batch applier, and filesystem guards.

use rusqlite::{params, Connection, OptionalExtension};
use std::collections::BTreeSet;

use tachyon_core::db::{map_sqlite_err, record_event, resolve_frn_path};
use tachyon_core::exit::{Error, Result};
use tachyon_core::fold;
use tachyon_core::paths::FrnCache;

pub const USN_REASON_DATA_OVERWRITE: u32 = 0x0000_0001;
pub const USN_REASON_FILE_CREATE: u32 = 0x0000_0100;
pub const USN_REASON_FILE_DELETE: u32 = 0x0000_0200;
pub const USN_REASON_RENAME_OLD_NAME: u32 = 0x0000_1000;
pub const USN_REASON_RENAME_NEW_NAME: u32 = 0x0000_2000;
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
    tx.execute("DELETE FROM tachyon_fts WHERE volume_id = ?1", [volume_id])
        .map_err(map_sqlite_err)?;
    tx.execute(
        "DELETE FROM tachyon_files WHERE volume_id = ?1",
        [volume_id],
    )
    .map_err(map_sqlite_err)?;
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
) -> Result<()> {
    let tx = conn.transaction().map_err(map_sqlite_err)?;
    let mut cache = FrnCache::default();
    let mut moved_dirs: BTreeSet<i64> = BTreeSet::new();

    for rec in records {
        if (rec.reason & USN_REASON_FILE_DELETE) != 0 {
            // Recursive CTE deletes the node and every descendant directory/file.
            let descendants: Vec<i64> = {
                let mut stmt = tx
                    .prepare(
                        "WITH RECURSIVE sub(frn) AS (
                           SELECT ?2
                           UNION ALL
                           SELECT f.frn FROM tachyon_files f
                           JOIN sub s ON f.parent_frn = s.frn
                           WHERE f.volume_id = ?1
                         )
                         SELECT frn FROM sub",
                    )
                    .map_err(map_sqlite_err)?;
                let rows = stmt
                    .query_map(params![volume_id, rec.frn], |r| r.get::<_, i64>(0))
                    .map_err(map_sqlite_err)?;
                let mut list = Vec::new();
                for r in rows {
                    list.push(r.map_err(map_sqlite_err)?);
                }
                list
            };

            for victim_frn in descendants {
                tx.execute(
                    "DELETE FROM tachyon_fts WHERE volume_id = ?1 AND frn = ?2",
                    params![volume_id, victim_frn],
                )
                .map_err(map_sqlite_err)?;
                tx.execute(
                    "DELETE FROM tachyon_files WHERE volume_id = ?1 AND frn = ?2",
                    params![volume_id, victim_frn],
                )
                .map_err(map_sqlite_err)?;
            }
            cache.invalidate_volume(volume_id);
            continue;
        }

        // Skip bare OLD_NAME when paired with NEW_NAME or when only old name arrives prior to new name.
        if (rec.reason & USN_REASON_RENAME_OLD_NAME) != 0
            && (rec.reason & USN_REASON_RENAME_NEW_NAME) == 0
        {
            continue;
        }

        let kind = if (rec.attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 {
            "dir"
        } else if (rec.attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            "link"
        } else {
            "file"
        };

        tx.execute(
            "INSERT INTO tachyon_files (volume_id, frn, parent_frn, name, depth, kind, size, mtime, attrs)
             VALUES (?1, ?2, ?3, ?4, 1, ?5, NULL, ?6, ?7)
             ON CONFLICT(volume_id, frn) DO UPDATE SET
               parent_frn = excluded.parent_frn,
               name = excluded.name,
               kind = excluded.kind,
               mtime = COALESCE(excluded.mtime, tachyon_files.mtime),
               attrs = excluded.attrs",
            params![
                volume_id,
                rec.frn,
                rec.parent_frn,
                rec.name,
                kind,
                rec.timestamp,
                rec.attrs as i64
            ],
        )
        .map_err(map_sqlite_err)?;

        let full_path = resolve_frn_path(&tx, &mut cache, volume_id, rec.frn, mount, root_frn)?;
        tx.execute(
            "DELETE FROM tachyon_fts WHERE volume_id = ?1 AND frn = ?2",
            params![volume_id, rec.frn],
        )
        .map_err(map_sqlite_err)?;
        tx.execute(
            "INSERT INTO tachyon_fts (name, path, volume_id, frn) VALUES (?1, ?2, ?3, ?4)",
            params![fold::nfc(&rec.name), full_path, volume_id, rec.frn],
        )
        .map_err(map_sqlite_err)?;

        if kind == "dir" && (rec.reason & USN_REASON_RENAME_NEW_NAME) != 0 {
            moved_dirs.insert(rec.frn);
        }
    }

    // Recompute paths for all descendants of renamed/moved directories.
    for dir_frn in moved_dirs {
        cache.invalidate_volume(volume_id);
        let descendants: Vec<(i64, String)> = {
            let mut stmt = tx
                .prepare(
                    "WITH RECURSIVE sub(frn) AS (
                       SELECT frn FROM tachyon_files WHERE volume_id = ?1 AND parent_frn = ?2
                       UNION ALL
                       SELECT f.frn FROM tachyon_files f
                       JOIN sub s ON f.parent_frn = s.frn
                       WHERE f.volume_id = ?1
                     )
                     SELECT f.frn, f.name
                     FROM tachyon_files f
                     JOIN sub s ON f.frn = s.frn
                     WHERE f.volume_id = ?1",
                )
                .map_err(map_sqlite_err)?;
            let rows = stmt
                .query_map(params![volume_id, dir_frn], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(map_sqlite_err)?;
            let mut items = Vec::new();
            for r in rows {
                items.push(r.map_err(map_sqlite_err)?);
            }
            items
        };

        for (child_frn, child_name) in descendants {
            let new_path =
                resolve_frn_path(&tx, &mut cache, volume_id, child_frn, mount, root_frn)?;
            tx.execute(
                "DELETE FROM tachyon_fts WHERE volume_id = ?1 AND frn = ?2",
                params![volume_id, child_frn],
            )
            .map_err(map_sqlite_err)?;
            tx.execute(
                "INSERT INTO tachyon_fts (name, path, volume_id, frn) VALUES (?1, ?2, ?3, ?4)",
                params![fold::nfc(&child_name), new_path, volume_id, child_frn],
            )
            .map_err(map_sqlite_err)?;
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
    Ok(())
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
