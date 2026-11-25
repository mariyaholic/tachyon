//! Live USN journal reader (F01).
//!
//! The wire formats and the resume decision are plain functions with unit tests. The
//! `DeviceIoControl` calls sit behind `#[cfg(windows)]` and are compile-checked only on Linux.
//!
//! Per `usn` volume one thread: open `\\.\X:`, `FSCTL_QUERY_USN_JOURNAL`, decide how to resume,
//! run the initial load when the cursor is 0, then loop on `FSCTL_READ_USN_JOURNAL` with
//! `BytesToWaitFor = 1` and `Timeout = 0`. The call blocks in the kernel, so an idle volume costs
//! no CPU. Batches of up to 512 records go through `apply_usn_batch_with`; the cursor is stored in
//! the same transaction.

use rusqlite::{params, Connection};

use tachyon_core::db::{map_sqlite_err, record_event, set_meta};
use tachyon_core::exit::{Error, Result};

use crate::busy::retry_busy;
use crate::stat_pass::{refresh_sizes_until, DirLister};
use crate::usn::{
    apply_usn_batch_with, parse_usn_records, BatchOptions, SubtreeWalk, UsnRecord,
    USN_REASON_DATA_EXTEND, USN_REASON_DATA_OVERWRITE, USN_REASON_DATA_TRUNCATION,
    USN_REASON_FILE_CREATE, USN_REASON_FILE_DELETE, USN_REASON_HARD_LINK_CHANGE,
    USN_REASON_RENAME_NEW_NAME, USN_REASON_RENAME_OLD_NAME,
};

pub const FSCTL_QUERY_USN_JOURNAL: u32 = 0x0009_00f4;
pub const FSCTL_READ_USN_JOURNAL: u32 = 0x0009_00bb;
pub const FSCTL_ENUM_USN_DATA: u32 = 0x0009_00b3;
pub const FSCTL_CREATE_USN_JOURNAL: u32 = 0x0009_00e7;
/// `ERROR_JOURNAL_NOT_ACTIVE`: the volume is NTFS but has no change journal yet. Secondary
/// drives often start this way; Windows creates the system drive's journal itself.
pub const ERROR_JOURNAL_NOT_ACTIVE: u32 = 1179;
/// `ERROR_JOURNAL_DELETE_IN_PROGRESS`.
pub const ERROR_JOURNAL_DELETE_IN_PROGRESS: u32 = 1178;
/// Size of a journal Tachyon creates: Windows' own default for a system drive.
pub const NEW_JOURNAL_MAX: u64 = 32 << 20;
pub const NEW_JOURNAL_DELTA: u64 = 8 << 20;

/// Records per transaction in the live loop.
pub const LIVE_BATCH: usize = 512;
/// Read buffer: 1 MB.
pub const READ_BUFFER: usize = 1 << 20;

/// Reasons the live loop asks the journal for.
pub const REASON_MASK: u32 = USN_REASON_FILE_CREATE
    | USN_REASON_FILE_DELETE
    | USN_REASON_RENAME_OLD_NAME
    | USN_REASON_RENAME_NEW_NAME
    | USN_REASON_DATA_OVERWRITE
    | USN_REASON_DATA_EXTEND
    | USN_REASON_DATA_TRUNCATION
    | USN_REASON_HARD_LINK_CHANGE
    | 0x0000_8000; // USN_REASON_BASIC_INFO_CHANGE (attributes such as hidden)

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JournalInfo {
    pub journal_id: i64,
    pub first_usn: i64,
    pub next_usn: i64,
    pub lowest_valid_usn: i64,
    pub max_usn: i64,
}

/// Parses `USN_JOURNAL_DATA_V0` (and the V1/V2 prefix, which has the same leading fields).
pub fn parse_journal_data(buf: &[u8]) -> Result<JournalInfo> {
    if buf.len() < 40 {
        return Err(Error::Io {
            context: "parse USN_JOURNAL_DATA",
            source: std::io::Error::new(std::io::ErrorKind::InvalidData, "short buffer"),
        });
    }
    let i = |o: usize| i64::from_le_bytes(buf[o..o + 8].try_into().expect("8 bytes"));
    Ok(JournalInfo {
        journal_id: i(0),
        first_usn: i(8),
        next_usn: i(16),
        lowest_valid_usn: i(24),
        max_usn: i(32),
    })
}

/// `READ_USN_JOURNAL_DATA_V0` that blocks until at least one byte of records is available.
pub fn read_request(start_usn: i64, reason_mask: u32, journal_id: i64) -> [u8; 40] {
    let mut b = [0u8; 40];
    b[0..8].copy_from_slice(&start_usn.to_le_bytes());
    b[8..12].copy_from_slice(&reason_mask.to_le_bytes());
    // ReturnOnlyOnClose = 0 (bytes 12..16), Timeout = 0 (16..24)
    b[24..32].copy_from_slice(&1u64.to_le_bytes()); // BytesToWaitFor
    b[32..40].copy_from_slice(&journal_id.to_le_bytes());
    b
}

/// `CREATE_USN_JOURNAL_DATA`.
pub fn create_request(max_size: u64, delta: u64) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[0..8].copy_from_slice(&max_size.to_le_bytes());
    b[8..16].copy_from_slice(&delta.to_le_bytes());
    b
}

/// `MFT_ENUM_DATA_V0`.
pub fn enum_request(start_frn: i64, low_usn: i64, high_usn: i64) -> [u8; 24] {
    let mut b = [0u8; 24];
    b[0..8].copy_from_slice(&start_frn.to_le_bytes());
    b[8..16].copy_from_slice(&low_usn.to_le_bytes());
    b[16..24].copy_from_slice(&high_usn.to_le_bytes());
    b
}

/// Splits an output buffer into the leading 8-byte cursor (next USN, or next FRN for the
/// enumeration) and the record bytes.
pub fn split_output(buf: &[u8]) -> Result<(i64, &[u8])> {
    if buf.len() < 8 {
        return Err(Error::Io {
            context: "parse USN output header",
            source: std::io::Error::new(std::io::ErrorKind::InvalidData, "short buffer"),
        });
    }
    Ok((
        i64::from_le_bytes(buf[0..8].try_into().expect("8 bytes")),
        &buf[8..],
    ))
}

/// How a volume continues after a restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resume {
    /// Cursor 0 (new or rebuilt): capture `next_usn`, run the initial load, store the capture.
    Fresh,
    /// Read from the stored cursor.
    Continue,
    /// The stored cursor is below `lowest_valid_usn` (records were lost) or above `next_usn`
    /// (it names a position the journal has not reached). Rebuild.
    Wrapped,
    /// The journal was deleted and recreated. Rebuild.
    IdChanged,
}

pub fn decide_resume(
    stored_journal_id: Option<i64>,
    stored_next: i64,
    live: &JournalInfo,
) -> Resume {
    match stored_journal_id {
        Some(id) if id != live.journal_id => Resume::IdChanged,
        _ if stored_next == 0 => Resume::Fresh,
        // Below the oldest record kept, or beyond the tail: either way the cursor names records
        // that are gone or never existed, and a read from it fails.
        _ if stored_next < live.lowest_valid_usn || stored_next > live.next_usn => Resume::Wrapped,
        _ => Resume::Continue,
    }
}

/// Wipes the volume's rows and cursor after a journal wrap and records `journal_wrap`.
pub fn rebuild_after_wrap(
    conn: &mut Connection,
    volume_id: i64,
    live: &JournalInfo,
    now: i64,
) -> Result<()> {
    let tx = conn.transaction().map_err(map_sqlite_err)?;
    tachyon_core::db::wipe_volume_rows(&tx, volume_id)?;
    tx.execute(
        "UPDATE tachyon_volumes SET journal_id = ?2, next_usn = 0, state = 'indexing' WHERE id = ?1",
        params![volume_id, live.journal_id],
    )
    .map_err(map_sqlite_err)?;
    tx.commit().map_err(map_sqlite_err)?;
    record_event(
        conn,
        now,
        Some(volume_id),
        "journal_wrap",
        &format!(
            "stored cursor is outside the journal range (lowest valid usn {}, next usn {})",
            live.lowest_valid_usn, live.next_usn
        ),
    )
}

/// Stores a journal id on a volume that had none, without the `journal_reset` event.
pub fn adopt_journal_id(conn: &Connection, volume_id: i64, journal_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE tachyon_volumes SET journal_id = ?2 WHERE id = ?1 AND journal_id IS NULL",
        params![volume_id, journal_id],
    )
    .map_err(map_sqlite_err)?;
    Ok(())
}

/// `tachyon_meta` key `volume.<id>.phase`: `initial`, `catchup` or `live`. The palette's status
/// line reads it.
pub fn set_phase(conn: &Connection, volume_id: i64, phase: &str) -> Result<()> {
    set_meta(conn, &format!("volume.{volume_id}.phase"), phase)
}

/// The journal reached its tail: phase `live`, and state `idle` when the volume still says
/// `indexing`. A resume with nothing to catch up on applies no batch, and a batch is the only
/// other writer of `idle`.
pub fn mark_live(conn: &Connection, volume_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE tachyon_volumes SET state = 'idle' WHERE id = ?1 AND state = 'indexing'",
        [volume_id],
    )
    .map_err(map_sqlite_err)?;
    set_phase(conn, volume_id, "live")
}

/// One blocking read from the journal.
pub trait JournalSource {
    /// Records from `start_usn` plus the cursor to continue from. `None` means the read was
    /// cancelled (shutdown) and the loop should end.
    fn read(&mut self, start_usn: i64) -> Result<Option<(i64, Vec<UsnRecord>)>>;
}

pub struct LiveVolume<'a> {
    pub volume_id: i64,
    pub mount: &'a str,
    pub root_frn: i64,
    /// Where the pump reports what it is doing and how far the catch-up got.
    pub signal: Option<&'a crate::supervisor::StopSignal>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PumpReport {
    pub reads: usize,
    pub records: usize,
    pub sizes_refreshed: usize,
    pub subtrees_walked: usize,
    /// Folders listed again for hard-link names.
    pub link_dirs: usize,
}

/// Applies journal reads until `source` returns `None` or `stop()` is true. `walk` services the
/// subtree walks a batch requests. `on_live` runs once, the first time the cursor reaches
/// `live_at` (the journal tail when the catch-up began), before the loop blocks for new records.
#[allow(clippy::too_many_arguments)]
pub fn pump_journal(
    conn: &mut Connection,
    vol: &LiveVolume<'_>,
    start_usn: i64,
    source: &mut dyn JournalSource,
    options: &BatchOptions,
    lister: &dyn DirLister,
    walk: &mut dyn FnMut(&mut Connection, &SubtreeWalk) -> Result<usize>,
    live_at: i64,
    on_live: &mut dyn FnMut(&Connection) -> Result<()>,
    stop: &dyn Fn() -> bool,
    now: &dyn Fn() -> i64,
) -> Result<PumpReport> {
    let mut report = PumpReport::default();
    let mut cursor = start_usn;
    let mut live = false;
    let note = |what: &'static str, at: i64| {
        if let Some(sig) = vol.signal {
            sig.set_activity(what);
            sig.set_progress(at, live_at);
        }
    };
    while !stop() {
        if !live && cursor >= live_at {
            live = true;
            retry_busy(stop, || on_live(conn))?;
            if stop() {
                break;
            }
        }
        note(if live { "wait" } else { "read" }, cursor);
        let Some((next, records)) = source.read(cursor)? else {
            break;
        };
        report.reads += 1;
        report.records += records.len();
        if records.is_empty() {
            cursor = next;
            continue;
        }
        let chunks: Vec<&[UsnRecord]> = records.chunks(LIVE_BATCH).collect();
        let last = chunks.len() - 1;
        for (i, chunk) in chunks.into_iter().enumerate() {
            let chunk_next = if i == last {
                next
            } else {
                chunk.last().map_or(cursor, |r| r.usn)
            };
            note("apply", cursor);
            // A lost write lock rolls the whole batch back, so it can run again.
            let out = retry_busy(stop, || {
                apply_usn_batch_with(
                    conn,
                    vol.volume_id,
                    vol.mount,
                    Some(vol.root_frn),
                    chunk,
                    chunk_next,
                    now(),
                    options,
                )
            })?;
            if !out.size_refresh.is_empty() {
                note("sizes", cursor);
                report.sizes_refreshed += retry_busy(stop, || {
                    refresh_sizes_until(
                        conn,
                        vol.volume_id,
                        vol.mount,
                        Some(vol.root_frn),
                        &out.size_refresh,
                        lister,
                        stop,
                    )
                })?;
            }
            if !out.link_dirs.is_empty() {
                note("links", cursor);
                report.link_dirs += retry_busy(stop, || {
                    crate::links::sync_folders(
                        conn,
                        vol.volume_id,
                        vol.mount,
                        vol.root_frn,
                        &out.link_dirs,
                        lister,
                        &options.excludes,
                        stop,
                    )
                })?
                .dirs;
            }
            if !out.subtree_walks.is_empty() {
                note("walk", cursor);
            }
            for w in &out.subtree_walks {
                report.subtrees_walked += retry_busy(stop, || walk(conn, w))?;
            }
        }
        cursor = next;
    }
    Ok(report)
}

/// Parses one read into `(cursor, records)`.
pub fn parse_read_output(buf: &[u8]) -> Result<(i64, Vec<UsnRecord>)> {
    let (next, rest) = split_output(buf)?;
    Ok((next, parse_usn_records(rest)?))
}

#[cfg(windows)]
pub mod win {
    //! `DeviceIoControl` wrappers. Compile-checked on Linux, run on Windows only.

    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_HANDLE_EOF, ERROR_OPERATION_ABORTED,
        HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    use super::*;
    use crate::initial::EnumSource;

    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    /// Owned volume or file handle.
    pub struct Handle(pub HANDLE);

    // SAFETY: a kernel handle may be used from any thread.
    unsafe impl Send for Handle {}

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: the handle is owned and valid.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    fn last_error(context: &'static str) -> Error {
        Error::Io {
            context,
            source: std::io::Error::last_os_error(),
        }
    }

    /// Opens `\\.\X:` for journal access. Access denied maps to `Refused`: the volume then
    /// indexes in walk mode only.
    pub fn open_volume(mount: &str) -> Result<Handle> {
        open_volume_with(mount, GENERIC_READ)
    }

    fn open_volume_with(mount: &str, access: u32) -> Result<Handle> {
        let drive = mount.trim_end_matches(['\\', '/']);
        let path = wide(std::ffi::OsStr::new(&format!(r"\\.\{drive}")));
        // SAFETY: `path` is NUL-terminated.
        let h = unsafe {
            CreateFileW(
                path.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                null_mut(),
                OPEN_EXISTING,
                0,
                null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            // SAFETY: plain thread-local read.
            let code = unsafe { GetLastError() };
            if code == ERROR_ACCESS_DENIED {
                return Err(Error::Refused(format!(
                    "access denied opening {mount}; run the elevated service or use walk mode"
                )));
            }
            return Err(last_error("open volume for USN journal"));
        }
        Ok(Handle(h))
    }

    /// FRN of the file or directory at `path` (`GetFileInformationByHandle`).
    pub fn file_frn(path: &std::path::Path) -> Option<i64> {
        let w = wide(path.as_os_str());
        // SAFETY: `w` is NUL-terminated.
        let h = unsafe {
            CreateFileW(
                w.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                null_mut(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return None;
        }
        let handle = Handle(h);
        // SAFETY: zeroed struct is a valid output buffer.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: handle is valid, `info` outlives the call.
        let ok = unsafe { GetFileInformationByHandle(handle.0, &mut info) };
        if ok == 0 {
            return None;
        }
        Some(((u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow)) as i64)
    }

    /// FRN of the volume root directory (`C:\`), the `root_frn` stored on the volume row.
    pub fn root_frn(mount: &str) -> Result<i64> {
        file_frn(std::path::Path::new(mount)).ok_or_else(|| last_error("read volume root FRN"))
    }

    fn ioctl(
        h: &Handle,
        code: u32,
        input: &[u8],
        out: &mut [u8],
        context: &'static str,
    ) -> std::result::Result<u32, u32> {
        let mut returned = 0u32;
        let (inp, inlen) = if input.is_empty() {
            (null::<c_void>(), 0)
        } else {
            (input.as_ptr().cast::<c_void>(), input.len() as u32)
        };
        let _ = context;
        // SAFETY: buffers are valid for the lengths passed; no OVERLAPPED (synchronous).
        let ok = unsafe {
            DeviceIoControl(
                h.0,
                code,
                inp,
                inlen,
                out.as_mut_ptr().cast::<c_void>(),
                out.len() as u32,
                &mut returned,
                null_mut(),
            )
        };
        if ok == 0 {
            // SAFETY: plain thread-local read.
            Err(unsafe { GetLastError() })
        } else {
            Ok(returned)
        }
    }

    /// Queries the journal, creating it first when the volume has none.
    pub fn query_or_create_journal(h: &Handle, mount: &str) -> Result<JournalInfo> {
        for attempt in 0..30 {
            match query_raw(h) {
                Err(ERROR_JOURNAL_NOT_ACTIVE) if attempt == 0 => create_journal(mount)?,
                // A journal being deleted (`fsutil usn deletejournal`) cannot be created or read
                // until the delete ends.
                Err(ERROR_JOURNAL_NOT_ACTIVE | ERROR_JOURNAL_DELETE_IN_PROGRESS) => {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                }
                other => return journal_result(other),
            }
        }
        journal_result(query_raw(h))
    }

    fn create_journal(mount: &str) -> Result<()> {
        let h = open_volume_with(mount, GENERIC_READ | GENERIC_WRITE)?;
        let req = create_request(NEW_JOURNAL_MAX, NEW_JOURNAL_DELTA);
        match ioctl(
            &h,
            FSCTL_CREATE_USN_JOURNAL,
            &req,
            &mut [],
            "create USN journal",
        ) {
            Ok(_) | Err(ERROR_JOURNAL_DELETE_IN_PROGRESS) => Ok(()),
            Err(code) => Err(Error::Io {
                context: "FSCTL_CREATE_USN_JOURNAL",
                source: std::io::Error::from_raw_os_error(code as i32),
            }),
        }
    }

    fn query_raw(h: &Handle) -> std::result::Result<JournalInfo, u32> {
        let mut out = [0u8; 80];
        let n = ioctl(
            h,
            FSCTL_QUERY_USN_JOURNAL,
            &[],
            &mut out,
            "query USN journal",
        )?;
        parse_journal_data(&out[..n as usize]).map_err(|_| 13) // ERROR_INVALID_DATA
    }

    pub fn query_journal(h: &Handle) -> Result<JournalInfo> {
        journal_result(query_raw(h))
    }

    fn journal_result(r: std::result::Result<JournalInfo, u32>) -> Result<JournalInfo> {
        match r {
            Ok(info) => Ok(info),
            // ERROR_INVALID_FUNCTION (FAT, exFAT, network shares) and ERROR_NOT_SUPPORTED: this
            // volume has no change journal. That is a refusal (exit 4, use walk mode), not an
            // I/O failure.
            Err(code @ (1 | 50)) => Err(Error::Refused(format!(
                "this volume has no USN change journal (os error {code}); index it with --walk"
            ))),
            Err(code) => Err(Error::Io {
                context: "FSCTL_QUERY_USN_JOURNAL",
                source: std::io::Error::from_raw_os_error(code as i32),
            }),
        }
    }

    /// `FSCTL_ENUM_USN_DATA` as an [`EnumSource`].
    pub struct EnumData<'a> {
        pub handle: &'a Handle,
        pub next_frn: i64,
        pub high_usn: i64,
        pub buf: Vec<u8>,
    }

    impl<'a> EnumData<'a> {
        pub fn new(handle: &'a Handle, high_usn: i64) -> Self {
            Self {
                handle,
                next_frn: 0,
                high_usn,
                buf: vec![0u8; READ_BUFFER],
            }
        }
    }

    impl EnumSource for EnumData<'_> {
        fn next_batch(&mut self) -> Result<Option<Vec<UsnRecord>>> {
            let req = enum_request(self.next_frn, 0, self.high_usn);
            match ioctl(
                self.handle,
                FSCTL_ENUM_USN_DATA,
                &req,
                &mut self.buf,
                "enumerate USN data",
            ) {
                Ok(n) => {
                    let (next, recs) = parse_read_output(&self.buf[..n as usize])?;
                    self.next_frn = next;
                    Ok(Some(recs))
                }
                Err(ERROR_HANDLE_EOF) => Ok(None),
                Err(code) => Err(Error::Io {
                    context: "FSCTL_ENUM_USN_DATA",
                    source: std::io::Error::from_raw_os_error(code as i32),
                }),
            }
        }
    }

    /// `FSCTL_READ_USN_JOURNAL` as a [`JournalSource`]. A cancelled wait (`CancelSynchronousIo`
    /// at shutdown) ends the loop with `None`.
    pub struct ReadJournal<'a> {
        pub handle: &'a Handle,
        pub journal_id: i64,
        pub buf: Vec<u8>,
    }

    impl<'a> ReadJournal<'a> {
        pub fn new(handle: &'a Handle, journal_id: i64) -> Self {
            Self {
                handle,
                journal_id,
                buf: vec![0u8; READ_BUFFER],
            }
        }
    }

    impl JournalSource for ReadJournal<'_> {
        fn read(&mut self, start_usn: i64) -> Result<Option<(i64, Vec<UsnRecord>)>> {
            let req = read_request(start_usn, REASON_MASK, self.journal_id);
            match ioctl(
                self.handle,
                FSCTL_READ_USN_JOURNAL,
                &req,
                &mut self.buf,
                "read USN journal",
            ) {
                Ok(n) => Ok(Some(parse_read_output(&self.buf[..n as usize])?)),
                Err(ERROR_OPERATION_ABORTED) => Ok(None),
                Err(code) => Err(Error::Io {
                    context: "FSCTL_READ_USN_JOURNAL",
                    source: std::io::Error::from_raw_os_error(code as i32),
                }),
            }
        }
    }
}

/// Sets a flag when dropped.
#[cfg(windows)]
struct StopOnDrop<'a>(&'a std::sync::atomic::AtomicBool);

#[cfg(windows)]
impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Runs one USN volume until `stop`: resume decision, initial load or catch-up, then the live
/// loop. Access denied on the volume handle falls back to walk mode for that volume.
#[cfg(windows)]
pub fn run_usn_volume(
    db: &std::path::Path,
    cfg: &tachyon_core::config::Config,
    entry: &crate::volumes::PlanEntry,
    stop: &crate::supervisor::StopSignal,
    once: bool,
) -> Result<()> {
    use crate::initial::{initial_load_until, LoadTarget};
    use crate::stat_pass::{fill_sizes, lower_thread_priority, sizes_key, FindLister};
    use crate::supervisor::{excludes_of, WALK_RESCAN};
    use crate::volumes::{Mode, PlanEntry};
    use crate::walk::{walk_subtree, WalkOptions};
    use tachyon_core::db::{get_meta, get_volume, open_writer, upsert_volume};

    let now = || chrono::Utc::now().timestamp();
    let halt = || stop.is_stopped();
    let mut conn = retry_busy(&halt, || open_writer(db, cfg.busy_timeout_ms))?;
    // Access denied on the volume, or a volume with no change journal support: index it by
    // walking its folders instead of failing and restarting forever.
    let journal = win::open_volume(&entry.mount)
        .and_then(|h| win::query_or_create_journal(&h, &entry.mount).map(|info| (h, info)));
    let (handle, info) = match journal {
        Ok(pair) => pair,
        Err(Error::Refused(msg)) => {
            retry_busy(&halt, || {
                let vol = upsert_volume(
                    &conn,
                    &entry.mount,
                    entry.serial.map(i64::from),
                    "walk",
                    None,
                    Some(1),
                    "indexing",
                )?;
                record_event(&conn, now(), Some(vol), "walk_only", &msg)
            })?;
            let walk = PlanEntry {
                mode: Mode::Walk,
                ..entry.clone()
            };
            return crate::supervisor::run_walk_volume(db, cfg, &walk, stop, WALK_RESCAN);
        }
        Err(e) => return Err(e),
    };
    let root = win::root_frn(&entry.mount)?;
    // A resumed volume keeps state `idle` until the pump writes; only a load says `indexing`.
    let vol = retry_busy(&halt, || {
        let vol = upsert_volume(
            &conn,
            &entry.mount,
            entry.serial.map(i64::from),
            "usn",
            None,
            Some(root),
            "idle",
        )?;
        adopt_journal_id(&conn, vol, info.journal_id)?;
        Ok(vol)
    })?;
    let row = get_volume(&conn, vol)?
        .ok_or_else(|| Error::NotFound(format!("volume row {vol} vanished")))?;
    let mut resume = decide_resume(row.journal_id, row.next_usn, &info);
    match resume {
        Resume::IdChanged => {
            retry_busy(&halt, || {
                crate::usn::reconcile_journal_id(&mut conn, vol, info.journal_id, now())
            })?;
            resume = Resume::Fresh;
        }
        Resume::Wrapped => {
            retry_busy(&halt, || rebuild_after_wrap(&mut conn, vol, &info, now()))?;
            resume = Resume::Fresh;
        }
        _ => {}
    }
    let excludes = excludes_of(cfg);
    let walk_opts = WalkOptions {
        excludes: cfg.excludes.clone(),
        default_excludes: cfg.default_excludes,
        ..WalkOptions::default()
    };
    let mount = entry.mount.as_str();

    // Set when the pump returns, by any path, so the scope does not wait for a long size pass. An
    // interrupted pass leaves `sizes = partial` and the next run starts it again.
    let size_stop = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| -> Result<()> {
        let _stop_sizes = StopOnDrop(&size_stop);
        let start = if resume == Resume::Fresh {
            retry_busy(&halt, || {
                set_phase(&conn, vol, "initial")?;
                conn.execute(
                    "UPDATE tachyon_volumes SET state = 'indexing' WHERE id = ?1",
                    [vol],
                )
                .map_err(map_sqlite_err)?;
                Ok(())
            })?;
            // One drive loads at a time: two loads would fight over the disk heads and the
            // single SQLite write lock, and both would take longer than running in turn.
            stop.set_activity("load gate");
            let Some(_gate) = crate::initial::acquire_load_gate(&halt) else {
                return Ok(());
            };
            let captured = info.next_usn;
            // Enumerate every record. Bounding by `captured` would skip files whose last change
            // came after it, and the journal replay only brings back the ones whose change
            // reason is in REASON_MASK.
            let mut src = win::EnumData::new(&handle, i64::MAX);
            let target = LoadTarget {
                volume_id: vol,
                mount,
                root_frn: root,
            };
            stop.set_activity("load");
            let report = initial_load_until(
                &mut conn,
                &target,
                &mut src,
                &excludes,
                captured,
                now(),
                &halt,
            )?;
            if report.cancelled {
                return Ok(());
            }
            captured
        } else {
            row.next_usn
        };

        // Names of hard-linked files that the load could not see (see `links`). It runs before
        // the catch-up, so `index --volume` returns with them, and a stopped pass runs again on
        // the next start.
        if get_meta(&conn, &crate::links::links_key(vol))?.as_deref() != Some("complete") {
            stop.set_activity("links");
            let rep = crate::links::link_pass(
                &mut conn,
                vol,
                mount,
                root,
                &FindLister,
                &excludes,
                &halt,
            )?;
            if rep.cancelled {
                return Ok(());
            }
            retry_busy(&halt, || {
                record_event(
                    &conn,
                    now(),
                    Some(vol),
                    "links",
                    &format!(
                        "listed {} folders: {} names added, {} removed",
                        rep.dirs, rep.added, rep.removed
                    ),
                )
            })?;
        }

        let sizes_done = get_meta(&conn, &sizes_key(vol))?.as_deref() == Some("complete");
        if resume == Resume::Fresh || !sizes_done {
            let (db2, busy) = (db.to_path_buf(), cfg.busy_timeout_ms);
            let size_stop = &size_stop;
            scope.spawn(move || {
                lower_thread_priority();
                if let Ok(mut c2) = open_writer(&db2, busy) {
                    let cancel =
                        || stop.is_stopped() || size_stop.load(std::sync::atomic::Ordering::SeqCst);
                    if let Err(e) = fill_sizes(&mut c2, vol, mount, root, &FindLister, &cancel) {
                        eprintln!("tachyon-idx: size pass for {mount} ended: {e}");
                    }
                }
            });
        }

        let live_at = win::query_journal(&handle)?.next_usn;
        retry_busy(&halt, || set_phase(&conn, vol, "catchup"))?;
        let mut src = win::ReadJournal::new(&handle, info.journal_id);
        let target = LiveVolume {
            volume_id: vol,
            mount,
            root_frn: root,
            signal: Some(stop),
        };
        let caught_up = std::cell::Cell::new(false);
        pump_journal(
            &mut conn,
            &target,
            start,
            &mut src,
            &BatchOptions { excludes },
            &FindLister,
            &mut |c, w| {
                walk_subtree(
                    c,
                    vol,
                    mount,
                    std::path::Path::new(&w.path),
                    w.frn,
                    w.depth,
                    &walk_opts,
                    &win::file_frn,
                )
            },
            live_at,
            &mut |c| {
                caught_up.set(true);
                mark_live(c, vol)
            },
            &|| stop.is_stopped() || (once && caught_up.get()),
            &now,
        )?;
        // The scope now waits for the size pass to see its stop flag.
        stop.set_activity("size pass join");
        Ok(())
    })
}

/// `tachyon-idx index --volume X:`: initial load or catch-up, then return (Windows).
#[cfg(windows)]
pub fn index_volume_once(
    db: &std::path::Path,
    cfg: &tachyon_core::config::Config,
    mount: &str,
) -> Result<()> {
    let mount = crate::volumes::normalize_mount(mount);
    let serial = crate::volumes::discover()
        .into_iter()
        .find(|d| d.mount.eq_ignore_ascii_case(&mount))
        .map(|d| d.serial);
    let entry = crate::volumes::PlanEntry {
        mount,
        mode: crate::volumes::Mode::Usn,
        serial,
    };
    let stop = crate::supervisor::StopSignal::new();
    run_usn_volume(db, cfg, &entry, &stop, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stat_pass::ListedEntry;
    use crate::usn::FILE_ATTRIBUTE_DIRECTORY;
    use tachyon_core::db::{get_volume, open_writer, upsert_volume};

    fn info(id: i64, lowest: i64) -> JournalInfo {
        JournalInfo {
            journal_id: id,
            first_usn: 0,
            next_usn: 5000,
            lowest_valid_usn: lowest,
            max_usn: 1 << 40,
        }
    }

    #[test]
    fn journal_data_round_trip() {
        let mut b = Vec::new();
        for v in [77i64, 10, 5000, 20, 1 << 40, 1 << 20, 1 << 16] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        let j = parse_journal_data(&b).unwrap();
        assert_eq!(
            j,
            JournalInfo {
                journal_id: 77,
                first_usn: 10,
                next_usn: 5000,
                lowest_valid_usn: 20,
                max_usn: 1 << 40
            }
        );
        assert!(parse_journal_data(&b[..39]).is_err());
    }

    #[test]
    fn read_request_layout_blocks_for_one_byte() {
        let r = read_request(4096, REASON_MASK, 0x1122);
        assert_eq!(i64::from_le_bytes(r[0..8].try_into().unwrap()), 4096);
        assert_eq!(
            u32::from_le_bytes(r[8..12].try_into().unwrap()),
            REASON_MASK
        );
        assert_eq!(u32::from_le_bytes(r[12..16].try_into().unwrap()), 0);
        assert_eq!(
            u64::from_le_bytes(r[16..24].try_into().unwrap()),
            0,
            "Timeout 0"
        );
        assert_eq!(
            u64::from_le_bytes(r[24..32].try_into().unwrap()),
            1,
            "BytesToWaitFor 1"
        );
        assert_eq!(i64::from_le_bytes(r[32..40].try_into().unwrap()), 0x1122);
    }

    #[test]
    fn enum_request_layout() {
        let r = enum_request(9, 1, 2);
        assert_eq!(r.len(), 24);
        assert_eq!(i64::from_le_bytes(r[0..8].try_into().unwrap()), 9);
        assert_eq!(i64::from_le_bytes(r[16..24].try_into().unwrap()), 2);
    }

    #[test]
    fn output_splits_cursor_from_records() {
        let mut b = 777i64.to_le_bytes().to_vec();
        b.extend_from_slice(&[1, 2, 3]);
        let (c, rest) = split_output(&b).unwrap();
        assert_eq!((c, rest), (777, &[1u8, 2, 3][..]));
        assert!(split_output(&b[..7]).is_err());
        let (c, recs) = parse_read_output(&777i64.to_le_bytes()).unwrap();
        assert_eq!((c, recs.len()), (777, 0));
    }

    #[test]
    fn resume_decisions() {
        assert_eq!(decide_resume(None, 0, &info(1, 0)), Resume::Fresh);
        assert_eq!(decide_resume(Some(1), 0, &info(1, 0)), Resume::Fresh);
        assert_eq!(decide_resume(Some(1), 900, &info(1, 100)), Resume::Continue);
        assert_eq!(decide_resume(Some(1), 50, &info(1, 100)), Resume::Wrapped);
        assert_eq!(
            decide_resume(Some(1), 5001, &info(1, 100)),
            Resume::Wrapped,
            "cursor ahead of the journal tail"
        );
        assert_eq!(
            decide_resume(Some(1), 5000, &info(1, 100)),
            Resume::Continue,
            "cursor at the tail is current"
        );
        assert_eq!(
            decide_resume(Some(2), 900, &info(1, 100)),
            Resume::IdChanged
        );
        assert_eq!(decide_resume(None, 900, &info(1, 100)), Resume::Continue);
    }

    #[test]
    fn wrap_rebuild_clears_rows_and_records_event() {
        let dir = std::env::temp_dir().join(format!("tachyon-wrap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut conn = open_writer(&dir.join("sugu.sqlite"), 2000).unwrap();
        let vol = upsert_volume(&conn, r"C:\", Some(1), "usn", Some(1), Some(5), "idle").unwrap();
        conn.execute(
            "INSERT INTO tachyon_files VALUES (?1, 9, 5, 'a', 1, 'file', 1, 1, 0)",
            [vol],
        )
        .unwrap();
        rebuild_after_wrap(&mut conn, vol, &info(1, 100), 5).unwrap();
        let v = get_volume(&conn, vol).unwrap().unwrap();
        assert_eq!((v.next_usn, v.state.as_str()), (0, "indexing"));
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM tachyon_files", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
        let k: String = conn
            .query_row("SELECT kind FROM tachyon_events", [], |r| r.get(0))
            .unwrap();
        assert_eq!(k, "journal_wrap");
        let _ = std::fs::remove_dir_all(&dir);
    }

    struct Script(Vec<(i64, Vec<UsnRecord>)>);

    impl JournalSource for Script {
        fn read(&mut self, _start: i64) -> Result<Option<(i64, Vec<UsnRecord>)>> {
            Ok(if self.0.is_empty() {
                None
            } else {
                Some(self.0.remove(0))
            })
        }
    }

    fn rec(frn: i64, parent: i64, usn: i64, reason: u32, attrs: u32, name: &str) -> UsnRecord {
        UsnRecord {
            usn,
            frn,
            parent_frn: parent,
            reason,
            attrs,
            name: name.into(),
            timestamp: Some(1),
        }
    }

    struct SizeFake;
    impl DirLister for SizeFake {
        fn list(&self, _dir: &str) -> Option<Vec<ListedEntry>> {
            Some(vec![ListedEntry {
                name: "f.txt".into(),
                is_dir: false,
                size: 99,
            }])
        }
    }

    #[test]
    fn pump_applies_batches_stores_cursor_and_refreshes_sizes() {
        let dir = std::env::temp_dir().join(format!("tachyon-pump-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut conn = open_writer(&dir.join("sugu.sqlite"), 2000).unwrap();
        let vol = upsert_volume(&conn, r"C:\", Some(1), "usn", Some(1), Some(5), "idle").unwrap();
        let mut big = vec![rec(
            10,
            5,
            100,
            USN_REASON_FILE_CREATE,
            FILE_ATTRIBUTE_DIRECTORY,
            "d",
        )];
        for i in 0..600 {
            big.push(rec(
                100 + i,
                10,
                101 + i,
                USN_REASON_FILE_CREATE,
                0,
                &format!("x{i}.txt"),
            ));
        }
        big.push(rec(900, 10, 800, USN_REASON_FILE_CREATE, 0, "f.txt"));
        let mut src = Script(vec![(900, big), (950, Vec::new())]);
        let target = LiveVolume {
            volume_id: vol,
            mount: r"C:\",
            root_frn: 5,
            signal: None,
        };
        let mut walks = 0;
        let mut went_live = 0;
        let rep = pump_journal(
            &mut conn,
            &target,
            0,
            &mut src,
            &BatchOptions::default(),
            &SizeFake,
            &mut |_, _| {
                walks += 1;
                Ok(0)
            },
            900,
            &mut |_| {
                went_live += 1;
                Ok(())
            },
            &|| false,
            &|| 42,
        )
        .unwrap();
        assert_eq!(rep.reads, 2);
        assert_eq!(rep.records, 602);
        let v = get_volume(&conn, vol).unwrap().unwrap();
        assert_eq!(v.next_usn, 900, "last chunk stores the read's cursor");
        assert_eq!(v.indexed_at, Some(42));
        let size: Option<i64> = conn
            .query_row("SELECT size FROM tachyon_files WHERE frn = 900", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(size, Some(99));
        assert_eq!(walks, 0);
        assert_eq!(
            went_live, 1,
            "live hook fires once, after the cursor reaches the tail"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pump_and_size_pass_write_concurrently_without_busy_failures() {
        use crate::stat_pass::fill_sizes;
        let dir = std::env::temp_dir().join(format!("tachyon-pump3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("tree")).unwrap();
        let db = dir.join("sugu.sqlite");
        // Pump connection and size-pass connection, both with a 15 ms busy timeout.
        let mut pump_conn = open_writer(&db, 15).unwrap();
        let mut size_conn = open_writer(&db, 15).unwrap();
        let vol =
            upsert_volume(&pump_conn, r"C:\", Some(1), "usn", Some(1), Some(5), "idle").unwrap();
        // Many small directories for the size pass to walk, many batches for the pump.
        for d in 0..150 {
            size_conn
                .execute(
                    "INSERT INTO tachyon_files VALUES (?1, ?2, 5, ?3, 1, 'dir', NULL, 1, 0)",
                    params![vol, 1000 + d, format!("dir{d}")],
                )
                .unwrap();
            size_conn
                .execute(
                    "INSERT INTO tachyon_files VALUES (?1, ?2, ?3, 'f.txt', 2, 'file', NULL, 1, 0)",
                    params![vol, 20_000 + d, 1000 + d],
                )
                .unwrap();
        }
        // Every pass sees a new size, so every directory transaction writes.
        struct Changing(std::sync::atomic::AtomicI64);
        impl DirLister for Changing {
            fn list(&self, _dir: &str) -> Option<Vec<ListedEntry>> {
                let n = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Some(vec![ListedEntry {
                    name: "f.txt".into(),
                    is_dir: false,
                    size: n,
                }])
            }
        }
        let lister = Changing(std::sync::atomic::AtomicI64::new(1));
        let reads: Vec<(i64, Vec<UsnRecord>)> = (0..60)
            .map(|i| {
                (
                    1000 + i,
                    vec![rec(
                        5000 + i,
                        5,
                        900 + i,
                        USN_REASON_FILE_CREATE,
                        0,
                        &format!("n{i}.txt"),
                    )],
                )
            })
            .collect();
        let stop_flag = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            let sizes = s.spawn(|| {
                // Repeat the pass so it overlaps the pump for the whole run.
                while !stop_flag.load(std::sync::atomic::Ordering::SeqCst) {
                    fill_sizes(&mut size_conn, vol, r"C:\", 5, &lister, &|| false)
                        .expect("size pass must not fail with Busy");
                }
            });
            // A third writer holds the lock past both busy timeouts.
            let holder =
                crate::busy::lock_holder(db.clone(), 6, std::time::Duration::from_millis(60));
            let mut src = Script(reads);
            let target = LiveVolume {
                volume_id: vol,
                mount: r"C:\",
                root_frn: 5,
                signal: None,
            };
            let rep = pump_journal(
                &mut pump_conn,
                &target,
                0,
                &mut src,
                &BatchOptions::default(),
                &SizeFake,
                &mut |_, _| Ok(0),
                0,
                &mut |_| Ok(()),
                &|| false,
                &|| 7,
            )
            .expect("pump must not fail with Busy");
            holder.join().unwrap();
            stop_flag.store(true, std::sync::atomic::Ordering::SeqCst);
            sizes.join().unwrap();
            assert_eq!(rep.reads, 60);
        });
        let n: i64 = pump_conn
            .query_row(
                "SELECT COUNT(*) FROM tachyon_files WHERE name LIKE 'n%.txt'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 60);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resume_with_nothing_to_catch_up_ends_idle_and_live() {
        let dir = std::env::temp_dir().join(format!("tachyon-pump4-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut conn = open_writer(&dir.join("sugu.sqlite"), 2000).unwrap();
        // The worker upserts `indexing` on every start, even when the cursor is current.
        let vol =
            upsert_volume(&conn, r"C:\", Some(1), "usn", Some(1), Some(5), "indexing").unwrap();
        set_phase(&conn, vol, "catchup").unwrap();
        let mut src = Script(Vec::new());
        let target = LiveVolume {
            volume_id: vol,
            mount: r"C:\",
            root_frn: 5,
            signal: None,
        };
        pump_journal(
            &mut conn,
            &target,
            900,
            &mut src,
            &BatchOptions::default(),
            &SizeFake,
            &mut |_, _| Ok(0),
            900,
            &mut |c| mark_live(c, vol),
            &|| false,
            &|| 1,
        )
        .unwrap();
        assert_eq!(get_volume(&conn, vol).unwrap().unwrap().state, "idle");
        assert_eq!(
            tachyon_core::db::get_meta(&conn, &format!("volume.{vol}.phase"))
                .unwrap()
                .as_deref(),
            Some("live")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pump_stops_when_asked() {
        let dir = std::env::temp_dir().join(format!("tachyon-pump2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut conn = open_writer(&dir.join("sugu.sqlite"), 2000).unwrap();
        let vol = upsert_volume(&conn, r"C:\", Some(1), "usn", Some(1), Some(5), "idle").unwrap();
        let mut src = Script(vec![(1, Vec::new())]);
        let target = LiveVolume {
            volume_id: vol,
            mount: r"C:\",
            root_frn: 5,
            signal: None,
        };
        let rep = pump_journal(
            &mut conn,
            &target,
            0,
            &mut src,
            &BatchOptions::default(),
            &SizeFake,
            &mut |_, _| Ok(0),
            0,
            &mut |_| Ok(()),
            &|| true,
            &|| 1,
        )
        .unwrap();
        assert_eq!(rep.reads, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
