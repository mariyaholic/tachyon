//! Per-volume task table, shutdown and drive arrival/removal handling (F01, F06).
//!
//! One worker thread per job. The supervisor polls the drive bitmask every 10 s (no I/O). On
//! removal it stops that drive's workers and marks its volumes offline; on arrival it clears the
//! flag (a serial change rebuilds) and starts the drive's workers. Shutdown sets every task's
//! stop signal, calls the platform's I/O cancel on each reader thread (`CancelSynchronousIo` on
//! Windows), then joins.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use chrono::Utc;

use tachyon_core::config::Config;
use tachyon_core::db::{list_volumes, open_writer, upsert_volume};
use tachyon_core::excludes::Excludes;
use tachyon_core::exit::{Error, Result};
use tachyon_core::fold;

use crate::stat_pass::set_sizes_complete;
use crate::usn_live::set_phase;
use crate::volumes::{
    diff_drive_masks, mark_offline, mark_online, plan, Arrival, Mode, PlanEntry, VolumeInfo,
};
use crate::walk::{walk_directory, WalkOptions};

/// Drive poll interval.
pub const DRIVE_POLL: Duration = Duration::from_secs(10);
/// Walk-mode volumes are rescanned this often (they have no journal).
pub const WALK_RESCAN: Duration = Duration::from_secs(6 * 60 * 60);

/// Stop flag that a sleeping thread can wait on.
#[derive(Debug, Default)]
pub struct StopSignal {
    flag: AtomicBool,
    lock: Mutex<()>,
    cv: Condvar,
}

impl StopSignal {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn stop(&self) {
        self.flag.store(true, Ordering::SeqCst);
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.cv.notify_all();
    }

    pub fn is_stopped(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    /// Sleeps up to `d`; returns true when stopped (immediately or during the wait).
    pub fn wait(&self, d: Duration) -> bool {
        let guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_stopped() {
            return true;
        }
        let _ = self
            .cv
            .wait_timeout_while(guard, d, |_| !self.is_stopped())
            .unwrap_or_else(|e| e.into_inner());
        self.is_stopped()
    }
}

/// Source of drive facts. The real one reads Win32; tests script it.
pub trait Platform: Send + Sync {
    fn discover(&self) -> Vec<VolumeInfo>;
    fn drive_mask(&self) -> u32;
    /// Interrupts a thread blocked in a synchronous I/O call.
    fn cancel_io(&self, handle: &JoinHandle<Result<()>>);
}

pub struct RealPlatform;

impl Platform for RealPlatform {
    fn discover(&self) -> Vec<VolumeInfo> {
        crate::volumes::discover()
    }

    fn drive_mask(&self) -> u32 {
        crate::volumes::drive_mask()
    }

    #[cfg(windows)]
    fn cancel_io(&self, handle: &JoinHandle<Result<()>>) {
        use std::os::windows::io::AsRawHandle;
        // SAFETY: the raw handle belongs to a live JoinHandle we hold.
        unsafe {
            windows_sys::Win32::System::IO::CancelSynchronousIo(handle.as_raw_handle());
        }
    }

    #[cfg(not(windows))]
    fn cancel_io(&self, _handle: &JoinHandle<Result<()>>) {}
}

pub type WorkerFn = dyn Fn(PlanEntry, Arc<StopSignal>) -> Result<()> + Send + Sync;

struct Task {
    entry: PlanEntry,
    stop: Arc<StopSignal>,
    handle: JoinHandle<Result<()>>,
}

pub struct Supervisor {
    worker: Arc<WorkerFn>,
    tasks: BTreeMap<String, Task>,
}

fn task_key(mount: &str) -> String {
    fold::key(mount.trim_end_matches(['\\', '/']))
}

impl Supervisor {
    pub fn new(worker: Arc<WorkerFn>) -> Self {
        Self {
            worker,
            tasks: BTreeMap::new(),
        }
    }

    pub fn is_running(&self, mount: &str) -> bool {
        self.tasks
            .get(&task_key(mount))
            .is_some_and(|t| !t.handle.is_finished())
    }

    pub fn running(&self) -> Vec<String> {
        self.tasks
            .values()
            .filter(|t| !t.handle.is_finished())
            .map(|t| t.entry.mount.clone())
            .collect()
    }

    /// Starts a worker for `entry` unless one is already running for that mount.
    pub fn start(&mut self, entry: PlanEntry) {
        if self.is_running(&entry.mount) {
            return;
        }
        let stop = StopSignal::new();
        let worker = Arc::clone(&self.worker);
        let (e, s) = (entry.clone(), Arc::clone(&stop));
        let handle = std::thread::Builder::new()
            .name(format!("tachyon-{}", entry.mount))
            .spawn(move || worker(e, s))
            .expect("spawn volume worker");
        self.tasks.insert(
            task_key(&entry.mount),
            Task {
                entry,
                stop,
                handle,
            },
        );
    }

    /// Stops and joins every worker whose mount is on drive `letter`.
    pub fn stop_drive(&mut self, letter: char, platform: &dyn Platform) {
        let prefix = format!("{}:", letter.to_ascii_lowercase());
        let keys: Vec<String> = self
            .tasks
            .keys()
            .filter(|k| k.starts_with(&prefix))
            .cloned()
            .collect();
        for k in keys {
            if let Some(t) = self.tasks.remove(&k) {
                join_task(t, platform);
            }
        }
    }

    /// Finished workers with their results, removed from the table.
    pub fn reap(&mut self) -> Vec<(String, Result<()>)> {
        let done: Vec<String> = self
            .tasks
            .iter()
            .filter(|(_, t)| t.handle.is_finished())
            .map(|(k, _)| k.clone())
            .collect();
        let mut out = Vec::new();
        for k in done {
            if let Some(t) = self.tasks.remove(&k) {
                let res = t
                    .handle
                    .join()
                    .unwrap_or_else(|_| Err(Error::Busy("volume worker panicked".to_string())));
                out.push((t.entry.mount, res));
            }
        }
        out
    }

    /// Signals every worker, interrupts blocked reads, joins them all.
    pub fn shutdown(&mut self, platform: &dyn Platform) {
        for t in self.tasks.values() {
            t.stop.stop();
        }
        for (_, t) in std::mem::take(&mut self.tasks) {
            join_task(t, platform);
        }
    }
}

fn join_task(t: Task, platform: &dyn Platform) {
    t.stop.stop();
    // The worker may be blocked in the kernel. Interrupt until it returns.
    while !t.handle.is_finished() {
        platform.cancel_io(&t.handle);
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = t.handle.join();
}

fn drive_letter(mount: &str) -> Option<char> {
    let mut it = mount.chars();
    match (it.next(), it.next()) {
        (Some(c), Some(':')) if c.is_ascii_alphabetic() => Some(c.to_ascii_uppercase()),
        _ => None,
    }
}

/// Runs until `stop`. Starts a worker per planned job, then reacts to drive changes.
pub fn run(
    db_path: &Path,
    cfg: &Config,
    platform: Arc<dyn Platform>,
    worker: Arc<WorkerFn>,
    stop: &StopSignal,
    poll: Duration,
) -> Result<()> {
    let mut conn = open_writer(db_path, cfg.busy_timeout_ms)?;
    crate::migrate::ensure_fts_nfc(&mut conn)?;
    let mut sup = Supervisor::new(worker);
    let mut drives = platform.discover();
    for entry in plan(&drives, &cfg.roots, cfg.walk_removable) {
        sup.start(entry);
    }
    let mut mask = platform.drive_mask();

    while !stop.wait(poll) {
        for (mount, res) in sup.reap() {
            if let Err(e) = res {
                eprintln!("tachyon-idx: worker for {mount} ended: {e}");
            }
        }
        let now_mask = platform.drive_mask();
        if now_mask == mask {
            continue;
        }
        let (arrived, removed) = diff_drive_masks(mask, now_mask);
        mask = now_mask;
        let now = Utc::now().timestamp();
        for letter in removed {
            sup.stop_drive(letter, platform.as_ref());
            for v in list_volumes(&conn)? {
                if drive_letter(&v.mount) == Some(letter) {
                    mark_offline(&conn, v.id, now)?;
                }
            }
        }
        if !arrived.is_empty() {
            drives = platform.discover();
            for letter in &arrived {
                let serial = drives
                    .iter()
                    .find(|d| drive_letter(&d.mount) == Some(*letter))
                    .map(|d| d.serial);
                for v in list_volumes(&conn)? {
                    if drive_letter(&v.mount) == Some(*letter) {
                        let _: Arrival = mark_online(&mut conn, v.id, serial, now)?;
                    }
                }
            }
            for entry in plan(&drives, &cfg.roots, cfg.walk_removable) {
                if drive_letter(&entry.mount).is_some_and(|l| arrived.contains(&l)) {
                    sup.start(entry);
                }
            }
        }
    }
    sup.shutdown(platform.as_ref());
    Ok(())
}

/// Walk-mode worker: index the folder, then rescan every `rescan` until stopped.
pub fn run_walk_volume(
    db_path: &Path,
    cfg: &Config,
    entry: &PlanEntry,
    stop: &StopSignal,
    rescan: Duration,
) -> Result<()> {
    let mut conn = open_writer(db_path, cfg.busy_timeout_ms)?;
    let opts = WalkOptions {
        excludes: cfg.excludes.clone(),
        default_excludes: cfg.default_excludes,
        follow_links: cfg.follow_links,
        limit: None,
        rebuild: true,
    };
    loop {
        if stop.is_stopped() {
            return Ok(());
        }
        let report = walk_directory(
            &mut conn,
            Path::new(&entry.mount),
            &opts,
            Utc::now().timestamp(),
        )?;
        let vol = upsert_volume(
            &conn,
            &entry.mount,
            entry.serial.map(i64::from),
            "walk",
            None,
            Some(1),
            "idle",
        )?;
        debug_assert_eq!(vol, report.volume_id);
        set_phase(&conn, vol, "walk")?;
        set_sizes_complete(&conn, vol)?;
        if stop.wait(rescan) {
            return Ok(());
        }
    }
}

/// The worker the service and `tachyon-idx run` use.
pub fn default_worker(db_path: &Path, cfg: &Config) -> Arc<WorkerFn> {
    let (db, cfg) = (db_path.to_path_buf(), cfg.clone());
    Arc::new(move |entry, stop| match entry.mode {
        Mode::Walk => run_walk_volume(&db, &cfg, &entry, &stop, WALK_RESCAN),
        Mode::Usn => run_usn(&db, &cfg, &entry, &stop),
    })
}

#[cfg(windows)]
fn run_usn(db: &Path, cfg: &Config, entry: &PlanEntry, stop: &StopSignal) -> Result<()> {
    crate::usn_live::run_usn_volume(db, cfg, entry, stop, false)
}

#[cfg(not(windows))]
fn run_usn(_db: &Path, _cfg: &Config, _entry: &PlanEntry, _stop: &StopSignal) -> Result<()> {
    Err(Error::Unsupported(
        "USN journal indexing requires Windows".to_string(),
    ))
}

/// Exclusion matcher for a config.
pub fn excludes_of(cfg: &Config) -> Excludes {
    Excludes::new(cfg.excludes.clone(), cfg.default_excludes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::volumes::DriveType;
    use std::sync::atomic::AtomicU32;
    use tachyon_core::db::{get_meta, get_volume};

    struct Fake {
        mask: AtomicU32,
        drives: Mutex<Vec<VolumeInfo>>,
    }

    impl Platform for Fake {
        fn discover(&self) -> Vec<VolumeInfo> {
            self.drives.lock().unwrap().clone()
        }
        fn drive_mask(&self) -> u32 {
            self.mask.load(Ordering::SeqCst)
        }
        fn cancel_io(&self, _h: &JoinHandle<Result<()>>) {}
    }

    fn tmp(label: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("tachyon-sup-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn stop_signal_wakes_sleepers() {
        let s = StopSignal::new();
        let s2 = Arc::clone(&s);
        let t = std::thread::spawn(move || s2.wait(Duration::from_secs(30)));
        std::thread::sleep(Duration::from_millis(30));
        s.stop();
        assert!(t.join().unwrap());
        assert!(
            s.wait(Duration::from_secs(30)),
            "already stopped returns at once"
        );
    }

    #[test]
    fn supervisor_starts_once_stops_by_drive_and_joins_on_shutdown() {
        let started = Arc::new(AtomicU32::new(0));
        let st = Arc::clone(&started);
        let worker: Arc<WorkerFn> = Arc::new(move |_e, stop| {
            st.fetch_add(1, Ordering::SeqCst);
            while !stop.wait(Duration::from_millis(5)) {}
            Ok(())
        });
        let platform = Fake {
            mask: AtomicU32::new(0),
            drives: Mutex::new(Vec::new()),
        };
        let mut sup = Supervisor::new(worker);
        let entry = |m: &str| PlanEntry {
            mount: m.to_string(),
            mode: Mode::Walk,
            serial: None,
        };
        sup.start(entry(r"E:\"));
        sup.start(entry(r"E:\"));
        sup.start(entry(r"F:\x"));
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(started.load(Ordering::SeqCst), 2, "no duplicate worker");
        assert_eq!(sup.running().len(), 2);
        sup.stop_drive('E', &platform);
        assert_eq!(sup.running(), vec![r"F:\x".to_string()]);
        sup.shutdown(&platform);
        assert!(sup.running().is_empty());
    }

    #[test]
    fn reap_reports_worker_errors() {
        let worker: Arc<WorkerFn> =
            Arc::new(|_e, _s| Err(Error::Refused("access denied".to_string())));
        let mut sup = Supervisor::new(worker);
        sup.start(PlanEntry {
            mount: r"C:\".into(),
            mode: Mode::Usn,
            serial: None,
        });
        std::thread::sleep(Duration::from_millis(50));
        let done = sup.reap();
        assert_eq!(done.len(), 1);
        assert!(done[0].1.is_err());
    }

    #[test]
    fn walk_worker_indexes_and_stops_promptly() {
        let dir = tmp("walkworker");
        let tree = dir.join("tree");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::write(tree.join("one.txt"), b"1").unwrap();
        let db = dir.join("sugu.sqlite");
        let cfg = Config::default();
        let entry = PlanEntry {
            mount: tree.to_string_lossy().into_owned(),
            mode: Mode::Walk,
            serial: Some(5),
        };
        let stop = StopSignal::new();
        let (d, c, e, s) = (db.clone(), cfg.clone(), entry.clone(), Arc::clone(&stop));
        let t =
            std::thread::spawn(move || run_walk_volume(&d, &c, &e, &s, Duration::from_secs(3600)));
        let conn = open_writer(&db, 2000).unwrap();
        let mut phase = None;
        for _ in 0..200 {
            if let Some(v) = list_volumes(&conn).unwrap().first() {
                phase = get_meta(&conn, &format!("volume.{}.phase", v.id)).unwrap();
                if phase.is_some() {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        stop.stop();
        t.join().unwrap().unwrap();
        assert_eq!(phase.as_deref(), Some("walk"));
        let v = &list_volumes(&conn).unwrap()[0];
        assert_eq!((v.serial, v.state.as_str()), (Some(5), "idle"));
        let sizes = get_meta(&conn, &format!("volume.{}.sizes", v.id)).unwrap();
        assert_eq!(sizes.as_deref(), Some("complete"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_handles_removal_and_arrival_with_serial_change() {
        let dir = tmp("run");
        let db = dir.join("sugu.sqlite");
        let drive = |serial| VolumeInfo {
            mount: r"E:\".into(),
            fs_name: "exFAT".into(),
            serial,
            drive_type: DriveType::Removable,
        };
        let platform = Arc::new(Fake {
            mask: AtomicU32::new(1 << 4),
            drives: Mutex::new(vec![drive(7)]),
        });
        // A pre-existing walk volume for E:\ (as a previous run would have left it).
        {
            let conn = open_writer(&db, 2000).unwrap();
            let v = upsert_volume(&conn, r"E:\", Some(7), "walk", None, Some(1), "idle").unwrap();
            conn.execute(
                "INSERT INTO tachyon_files VALUES (?1, 9, 1, 'a.txt', 1, 'file', 1, 1, 0)",
                [v],
            )
            .unwrap();
        }
        let cfg = Config {
            walk_removable: true,
            ..Config::default()
        };
        let started = Arc::new(AtomicU32::new(0));
        let st = Arc::clone(&started);
        let worker: Arc<WorkerFn> = Arc::new(move |_e, stop| {
            st.fetch_add(1, Ordering::SeqCst);
            while !stop.wait(Duration::from_millis(5)) {}
            Ok(())
        });
        let stop = StopSignal::new();
        let (d2, c2, p2, s2) = (db.clone(), cfg.clone(), platform.clone(), Arc::clone(&stop));
        let t =
            std::thread::spawn(move || run(&d2, &c2, p2, worker, &s2, Duration::from_millis(15)));
        let wait_for = |f: &dyn Fn() -> bool| {
            for _ in 0..300 {
                if f() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            false
        };
        let conn = open_writer(&db, 2000).unwrap();
        let vid = list_volumes(&conn).unwrap()[0].id;
        assert!(wait_for(&|| started.load(Ordering::SeqCst) == 1));

        platform.mask.store(0, Ordering::SeqCst); // drive removed
        let offline = format!("volume.{vid}.offline");
        assert!(wait_for(
            &|| get_meta(&conn, &offline).unwrap().as_deref() == Some("1")
        ));
        assert_eq!(get_volume(&conn, vid).unwrap().unwrap().state, "stale");

        *platform.drives.lock().unwrap() = vec![drive(8)]; // different disk
        platform.mask.store(1 << 4, Ordering::SeqCst);
        assert!(wait_for(&|| started.load(Ordering::SeqCst) == 2));
        assert!(get_meta(&conn, &offline).unwrap().is_none());
        let files: i64 = conn
            .query_row("SELECT COUNT(*) FROM tachyon_files", [], |r| r.get(0))
            .unwrap();
        assert_eq!(files, 0, "serial change rebuilt the volume");
        let rebuilds: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM tachyon_events WHERE kind='rebuild'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rebuilds, 1);
        stop.stop();
        t.join().unwrap().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
