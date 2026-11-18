//! Volume discovery, mode choice and arrival/removal handling (F06).
//!
//! Mode choice: an NTFS fixed drive uses the USN journal. Any other drive is walked when a
//! configured root lies on it or `walk_removable` is set, and is skipped otherwise. Configured
//! `roots` that are folders always index in walk mode. A serial number change on a returning
//! drive rebuilds that volume (answers spec open question 4).

use rusqlite::{params, Connection};

use tachyon_core::db::{get_volume, map_sqlite_err, record_event};
use tachyon_core::exit::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveType {
    Fixed,
    Removable,
    Remote,
    Optical,
    Ram,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeInfo {
    /// Drive root such as `C:\`.
    pub mount: String,
    pub fs_name: String,
    pub serial: u32,
    pub drive_type: DriveType,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Usn,
    Walk,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Usn => "usn",
            Self::Walk => "walk",
        }
    }
}

/// One indexing job: a drive in USN mode, or a drive or folder in walk mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanEntry {
    /// Drive root (usn, or walk of a whole drive) or the configured folder.
    pub mount: String,
    pub mode: Mode,
    pub serial: Option<u32>,
}

fn norm(p: &str) -> String {
    tachyon_core::fold::key(p.trim_end_matches(['\\', '/'])).replace('/', "\\")
}

fn is_under(path: &str, base: &str) -> bool {
    let (p, b) = (norm(path), norm(base));
    p == b || p.starts_with(&format!("{b}\\"))
}

/// Mode for one discovered drive, or `None` when it is skipped.
pub fn choose_mode(info: &VolumeInfo, roots: &[String], walk_removable: bool) -> Option<Mode> {
    if info.fs_name.eq_ignore_ascii_case("ntfs") && info.drive_type == DriveType::Fixed {
        return Some(Mode::Usn);
    }
    let has_root = roots.iter().any(|r| is_under(r, &info.mount));
    if has_root || walk_removable {
        match info.drive_type {
            DriveType::Optical => None,
            _ => Some(Mode::Walk),
        }
    } else {
        None
    }
}

/// Builds the job list from discovered drives and configured roots. A root that is a drive root
/// of a USN volume is covered by that volume. Other roots become walk jobs on their own path.
pub fn plan(drives: &[VolumeInfo], roots: &[String], walk_removable: bool) -> Vec<PlanEntry> {
    let mut out: Vec<PlanEntry> = Vec::new();
    for d in drives {
        match choose_mode(d, roots, walk_removable) {
            Some(Mode::Usn) => out.push(PlanEntry {
                mount: d.mount.clone(),
                mode: Mode::Usn,
                serial: Some(d.serial),
            }),
            Some(Mode::Walk) => {
                let drive_walk = walk_removable && d.drive_type != DriveType::Fixed;
                if drive_walk {
                    out.push(PlanEntry {
                        mount: d.mount.clone(),
                        mode: Mode::Walk,
                        serial: Some(d.serial),
                    });
                }
            }
            None => {}
        }
    }
    for r in roots {
        let covered = out.iter().any(|e| {
            (e.mode == Mode::Usn && norm(&e.mount) == norm(r)) || norm(&e.mount) == norm(r)
        });
        if covered
            || out
                .iter()
                .any(|e| e.mode == Mode::Walk && is_under(r, &e.mount))
        {
            continue;
        }
        let serial = drives
            .iter()
            .find(|d| is_under(r, &d.mount))
            .map(|d| d.serial);
        out.push(PlanEntry {
            mount: r.clone(),
            mode: Mode::Walk,
            serial,
        });
    }
    out
}

/// Drive letters that appeared or vanished between two `GetLogicalDrives` bitmasks.
pub fn diff_drive_masks(prev: u32, now: u32) -> (Vec<char>, Vec<char>) {
    let letters = |m: u32| -> Vec<char> {
        (0..26)
            .filter(|i| m & (1 << i) != 0)
            .map(|i| (b'A' + i as u8) as char)
            .collect()
    };
    (letters(now & !prev), letters(prev & !now))
}

/// What to do with a volume row when its drive shows up again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arrival {
    /// First time seen, or serial unchanged: keep rows and resume.
    Resume,
    /// Serial changed: a different disk is in the slot.
    Rebuilt,
}

/// Records removal: `state = 'stale'` and `volume.<id>.offline = 1`. Rows stay.
pub fn mark_offline(conn: &Connection, volume_id: i64, now: i64) -> Result<()> {
    conn.execute(
        "UPDATE tachyon_volumes SET state = 'stale' WHERE id = ?1",
        [volume_id],
    )
    .map_err(map_sqlite_err)?;
    tachyon_core::db::set_meta(conn, &format!("volume.{volume_id}.offline"), "1")?;
    record_event(conn, now, Some(volume_id), "offline", "drive removed")
}

/// Clears the offline flag. When the serial differs from the stored one, wipes the volume's rows
/// and cursor and records a `rebuild` event.
pub fn mark_online(
    conn: &mut Connection,
    volume_id: i64,
    live_serial: Option<u32>,
    now: i64,
) -> Result<Arrival> {
    conn.execute(
        "DELETE FROM tachyon_meta WHERE key = ?1",
        [format!("volume.{volume_id}.offline")],
    )
    .map_err(map_sqlite_err)?;
    let Some(vol) = get_volume(conn, volume_id)? else {
        return Ok(Arrival::Resume);
    };
    let changed = match (vol.serial, live_serial) {
        (Some(old), Some(new)) => old != i64::from(new),
        _ => false,
    };
    if !changed {
        conn.execute(
            "UPDATE tachyon_volumes SET state = 'idle' WHERE id = ?1 AND state = 'stale'",
            [volume_id],
        )
        .map_err(map_sqlite_err)?;
        record_event(conn, now, Some(volume_id), "online", "drive returned")?;
        return Ok(Arrival::Resume);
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
        "UPDATE tachyon_volumes SET serial = ?2, next_usn = 0, journal_id = NULL,
           state = 'indexing', indexed_at = NULL WHERE id = ?1",
        params![volume_id, live_serial.map(i64::from)],
    )
    .map_err(map_sqlite_err)?;
    tx.execute(
        "DELETE FROM tachyon_meta WHERE key LIKE ?1",
        [format!("volume.{volume_id}.%")],
    )
    .map_err(map_sqlite_err)?;
    tx.commit().map_err(map_sqlite_err)?;
    record_event(
        conn,
        now,
        Some(volume_id),
        "rebuild",
        &format!(
            "serial changed from {:?} to {:?}",
            vol.serial,
            live_serial.map(i64::from)
        ),
    )?;
    Ok(Arrival::Rebuilt)
}

/// Lists local drives. Windows only; elsewhere the configured roots are the only sources.
#[cfg(windows)]
pub fn discover() -> Vec<VolumeInfo> {
    use windows_sys::Win32::Storage::FileSystem::{
        GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    };

    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_REMOTE: u32 = 4;
    const DRIVE_CDROM: u32 = 5;
    const DRIVE_RAMDISK: u32 = 6;

    let mut out = Vec::new();
    // SAFETY: no pointers.
    let mask = unsafe { GetLogicalDrives() };
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i as u8) as char;
        let mount = format!("{letter}:\\");
        let wide: Vec<u16> = mount.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is NUL-terminated.
        let dt = unsafe { GetDriveTypeW(wide.as_ptr()) };
        let drive_type = match dt {
            DRIVE_REMOVABLE => DriveType::Removable,
            DRIVE_FIXED => DriveType::Fixed,
            DRIVE_REMOTE => DriveType::Remote,
            DRIVE_CDROM => DriveType::Optical,
            DRIVE_RAMDISK => DriveType::Ram,
            _ => DriveType::Unknown,
        };
        if matches!(drive_type, DriveType::Optical | DriveType::Unknown) {
            continue;
        }
        let mut fs = [0u16; 32];
        let mut serial = 0u32;
        // SAFETY: buffers are valid for the sizes passed; unused outputs are null.
        let ok = unsafe {
            GetVolumeInformationW(
                wide.as_ptr(),
                std::ptr::null_mut(),
                0,
                &mut serial,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                fs.as_mut_ptr(),
                fs.len() as u32,
            )
        };
        if ok == 0 {
            continue;
        }
        let len = fs.iter().position(|&c| c == 0).unwrap_or(fs.len());
        out.push(VolumeInfo {
            mount,
            fs_name: String::from_utf16_lossy(&fs[..len]),
            serial,
            drive_type,
        });
    }
    out
}

#[cfg(not(windows))]
pub fn discover() -> Vec<VolumeInfo> {
    Vec::new()
}

/// Bitmask of present drive letters (cheap: no I/O).
#[cfg(windows)]
pub fn drive_mask() -> u32 {
    // SAFETY: no pointers.
    unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() }
}

#[cfg(not(windows))]
pub fn drive_mask() -> u32 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use tachyon_core::db::{get_meta, open_writer, upsert_volume};

    fn drive(letter: char, fs: &str, t: DriveType, serial: u32) -> VolumeInfo {
        VolumeInfo {
            mount: format!("{letter}:\\"),
            fs_name: fs.to_string(),
            serial,
            drive_type: t,
        }
    }

    #[test]
    fn ntfs_fixed_uses_usn_everything_else_needs_a_reason() {
        let c = drive('C', "NTFS", DriveType::Fixed, 1);
        let u = drive('E', "exFAT", DriveType::Removable, 2);
        let n = drive('F', "NTFS", DriveType::Removable, 3);
        assert_eq!(choose_mode(&c, &[], false), Some(Mode::Usn));
        assert_eq!(choose_mode(&u, &[], false), None);
        assert_eq!(choose_mode(&u, &[], true), Some(Mode::Walk));
        assert_eq!(
            choose_mode(&u, &["E:\\Photos".to_string()], false),
            Some(Mode::Walk)
        );
        assert_eq!(
            choose_mode(&n, &[], false),
            None,
            "removable NTFS is not USN"
        );
        let cd = drive('D', "CDFS", DriveType::Optical, 4);
        assert_eq!(choose_mode(&cd, &[], true), None);
    }

    #[test]
    fn plan_adds_roots_and_dedupes() {
        let drives = vec![
            drive('C', "NTFS", DriveType::Fixed, 1),
            drive('E', "exFAT", DriveType::Removable, 2),
        ];
        let roots = vec![
            r"C:\".to_string(),
            r"E:\Photos".to_string(),
            r"\\nas\share".to_string(),
        ];
        let p = plan(&drives, &roots, false);
        let got: Vec<(&str, Mode)> = p.iter().map(|e| (e.mount.as_str(), e.mode)).collect();
        assert_eq!(
            got,
            vec![
                (r"C:\", Mode::Usn),
                (r"E:\Photos", Mode::Walk),
                (r"\\nas\share", Mode::Walk)
            ]
        );
        assert_eq!(p[1].serial, Some(2));
        assert_eq!(p[2].serial, None);
        // whole removable drive walked: its folder roots are covered
        let p = plan(&drives, &roots, true);
        assert!(p.iter().any(|e| e.mount == r"E:\" && e.mode == Mode::Walk));
        assert!(!p.iter().any(|e| e.mount == r"E:\Photos"));
    }

    #[test]
    fn drive_mask_diff_names_letters() {
        let prev = 0b0000_0100; // C
        let now = 0b0001_0100; // C, E
        assert_eq!(diff_drive_masks(prev, now), (vec!['E'], vec![]));
        assert_eq!(diff_drive_masks(now, prev), (vec![], vec!['E']));
        assert_eq!(diff_drive_masks(prev, prev), (vec![], vec![]));
    }

    fn db(label: &str) -> (std::path::PathBuf, Connection, i64) {
        let dir = std::env::temp_dir().join(format!("tachyon-vol-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let conn = open_writer(&dir.join("sugu.sqlite"), 2000).unwrap();
        let vol = upsert_volume(&conn, r"E:\", Some(2), "walk", None, Some(1), "idle").unwrap();
        conn.execute(
            "INSERT INTO tachyon_files VALUES (?1, 9, 1, 'a.txt', 1, 'file', 1, 1, 0)",
            [vol],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO tachyon_fts (name, path, volume_id, frn) VALUES ('a.txt', 'E:\\a.txt', ?1, 9)",
            [vol],
        )
        .unwrap();
        (dir, conn, vol)
    }

    #[test]
    fn offline_then_same_serial_resumes_and_keeps_rows() {
        let (dir, mut conn, vol) = db("resume");
        mark_offline(&conn, vol, 10).unwrap();
        assert_eq!(
            get_meta(&conn, &format!("volume.{vol}.offline"))
                .unwrap()
                .as_deref(),
            Some("1")
        );
        assert_eq!(get_volume(&conn, vol).unwrap().unwrap().state, "stale");
        let a = mark_online(&mut conn, vol, Some(2), 20).unwrap();
        assert_eq!(a, Arrival::Resume);
        assert!(get_meta(&conn, &format!("volume.{vol}.offline"))
            .unwrap()
            .is_none());
        assert_eq!(get_volume(&conn, vol).unwrap().unwrap().state, "idle");
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM tachyon_files", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn serial_change_rebuilds_and_records_an_event() {
        let (dir, mut conn, vol) = db("rebuild");
        mark_offline(&conn, vol, 10).unwrap();
        let a = mark_online(&mut conn, vol, Some(99), 20).unwrap();
        assert_eq!(a, Arrival::Rebuilt);
        let files: i64 = conn
            .query_row("SELECT COUNT(*) FROM tachyon_files", [], |r| r.get(0))
            .unwrap();
        let fts: i64 = conn
            .query_row("SELECT COUNT(*) FROM tachyon_fts", [], |r| r.get(0))
            .unwrap();
        assert_eq!((files, fts), (0, 0));
        let v = get_volume(&conn, vol).unwrap().unwrap();
        assert_eq!((v.serial, v.state.as_str()), (Some(99), "indexing"));
        let kind: String = conn
            .query_row(
                "SELECT kind FROM tachyon_events WHERE kind='rebuild'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(kind, "rebuild");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Normalizes a `--volume` argument to the mount form the rest of the indexer uses: `C`, `c`,
/// `C:`, `C:\` and `C:/` all become `C:\`. Anything else (a mounted folder) gets a trailing
/// backslash. The device path for `\\.\C:` needs the colon, so a bare letter must not reach it.
pub fn normalize_mount(arg: &str) -> String {
    let t = arg.trim().trim_end_matches(['\\', '/']);
    let t = t.strip_suffix(':').unwrap_or(t);
    let mut chars = t.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        if c.is_ascii_alphabetic() {
            return format!("{}:\\", c.to_ascii_uppercase());
        }
    }
    format!("{}\\", arg.trim().trim_end_matches(['\\', '/']))
}

#[cfg(test)]
mod mount_tests {
    use super::normalize_mount;

    #[test]
    fn every_drive_spelling_becomes_letter_colon_backslash() {
        for a in ["C", "c", "C:", "c:", "C:\\", "C:/", " C: "] {
            assert_eq!(normalize_mount(a), "C:\\", "{a:?}");
        }
        assert_eq!(normalize_mount(r"D:\mnt\data"), r"D:\mnt\data\");
        assert_eq!(normalize_mount(r"D:\mnt\data\"), r"D:\mnt\data\");
    }
}
