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
use std::time::{Duration, Instant};

use chrono::Utc;

use tachyon_core::config::Config;
use tachyon_core::db::{
    list_volumes, open_writer, record_event, upsert_volume, write_heartbeat, HEARTBEAT_EVERY,
};
use tachyon_core::excludes::Excludes;
use tachyon_core::exit::{Error, Result};
use tachyon_core::fold;

use crate::busy::{retry_busy, retry_busy_for};
use crate::stat_pass::set_sizes_complete;
use crate::usn_live::set_phase;
use crate::volumes::{
    diff_drive_masks, mark_offline, mark_online, plan, Arrival, Mode, PlanEntry, VolumeInfo,
};
use crate::walk::{walk_directory_until, WalkOptions};

/// Drive poll interval.
pub const DRIVE_POLL: Duration = Duration::from_secs(10);
/// Pauses before restarting a worker that ended, indexed by the number of failures in a row. The
/// last entry repeats.
pub const RESTART_BACKOFF: [Duration; 3] = [
    Duration::from_secs(5),
    Duration::from_secs(30),
    Duration::from_secs(300),
];
/// A worker that ran this long before ending starts the failure count again.
pub const HEALTHY_RUN: Duration = Duration::from_secs(10 * 60);
/// Walk-mode volumes are rescanned this often (they have no journal).
pub const WALK_RESCAN: Duration = Duration::from_secs(6 * 60 * 60);

/// A failed worker is restarted early on a refresh request at most once per this gap.
pub const EARLY_RETRY_GAP: Duration = Duration::from_secs(10 * 60);

/// A walk volume rescans early on a refresh request only when its last walk ended this long ago.
pub const MIN_REFRESH_GAP: Duration = Duration::from_secs(60);

/// Stop flag that a sleeping thread can wait on. A poke wakes a sleeper without stopping it.
#[derive(Debug, Default)]
pub struct StopSignal {
    flag: AtomicBool,
    poked: AtomicBool,
    lock: Mutex<()>,
    cv: Condvar,
    /// What the worker is doing, for the `shutdown` event: a stop that takes long names it.
    activity: Mutex<&'static str>,
    /// Journal cursor and the catch-up target, for the same event.
    cursor: std::sync::atomic::AtomicI64,
    target: std::sync::atomic::AtomicI64,
}

/// How [`StopSignal::wait_or_poke`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wake {
    Stopped,
    Poked,
    Timeout,
}

impl StopSignal {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Records what the worker does now (`read`, `apply`, `sizes`, `walk`, ...).
    pub fn set_activity(&self, what: &'static str) {
        *self.activity.lock().unwrap_or_else(|e| e.into_inner()) = what;
    }

    pub fn activity(&self) -> &'static str {
        *self.activity.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Records the journal position and the catch-up target.
    pub fn set_progress(&self, cursor: i64, target: i64) {
        self.cursor.store(cursor, Ordering::Relaxed);
        self.target.store(target, Ordering::Relaxed);
    }

    pub fn progress(&self) -> (i64, i64) {
        (
            self.cursor.load(Ordering::Relaxed),
            self.target.load(Ordering::Relaxed),
        )
    }

    pub fn stop(&self) {
        self.flag.store(true, Ordering::SeqCst);
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.cv.notify_all();
    }

    pub fn is_stopped(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    /// Wakes a thread in [`StopSignal::wait_or_poke`] (a refresh request).
    pub fn poke(&self) {
        self.poked.store(true, Ordering::SeqCst);
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.cv.notify_all();
    }

    /// Sleeps up to `d`, waking early on stop or poke. A poke is consumed by the wait it ends.
    pub fn wait_or_poke(&self, d: Duration) -> Wake {
        let guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let woke = |_: &mut ()| !self.is_stopped() && !self.poked.load(Ordering::SeqCst);
        let _ = self
            .cv
            .wait_timeout_while(guard, d, woke)
            .unwrap_or_else(|e| e.into_inner());
        if self.is_stopped() {
            Wake::Stopped
        } else if self.poked.swap(false, Ordering::SeqCst) {
            Wake::Poked
        } else {
            Wake::Timeout
        }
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
    started: Instant,
}

/// A worker that ended without being stopped.
pub struct Reaped {
    pub entry: PlanEntry,
    pub result: Result<()>,
    pub ran_for: Duration,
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
                started: Instant::now(),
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
                let _ = join_task(t, platform);
            }
        }
    }

    /// Finished workers with their results, removed from the table.
    pub fn reap(&mut self) -> Vec<(String, Result<()>)> {
        self.reap_detailed()
            .into_iter()
            .map(|r| (r.entry.mount, r.result))
            .collect()
    }

    /// Like [`Supervisor::reap`], with the plan entry and how long each worker ran.
    pub fn reap_detailed(&mut self) -> Vec<Reaped> {
        let done: Vec<String> = self
            .tasks
            .iter()
            .filter(|(_, t)| t.handle.is_finished())
            .map(|(k, _)| k.clone())
            .collect();
        let mut out = Vec::new();
        for k in done {
            if let Some(t) = self.tasks.remove(&k) {
                let result = t
                    .handle
                    .join()
                    .unwrap_or_else(|_| Err(Error::Busy("volume worker panicked".to_string())));
                out.push(Reaped {
                    entry: t.entry,
                    result,
                    ran_for: t.started.elapsed(),
                });
            }
        }
        out
    }

    /// Signals every worker, interrupts blocked reads, joins them all.
    /// Passes a refresh request to every running worker.
    pub fn poke_all(&self) {
        for t in self.tasks.values() {
            t.stop.poke();
        }
    }

    /// Returns, by mount, how long each worker took to end after the stop and what it was doing
    /// when the stop arrived.
    pub fn shutdown(&mut self, platform: &dyn Platform) -> Vec<(String, Duration, String)> {
        let started = Instant::now();
        let mut doing = BTreeMap::new();
        for (k, t) in &self.tasks {
            let (cursor, target) = t.stop.progress();
            doing.insert(
                k.clone(),
                format!("{}, usn {cursor} of {target}", t.stop.activity()),
            );
            t.stop.stop();
        }
        let mut took = Vec::new();
        for (k, t) in std::mem::take(&mut self.tasks) {
            let mount = t.entry.mount.clone();
            let last = join_task(t, platform);
            let at_stop = doing.remove(&k).unwrap_or_default();
            took.push((
                mount,
                started.elapsed(),
                format!("at stop {at_stop}; last {last}"),
            ));
        }
        took
    }
}

/// Stops and joins one worker. Returns the last activity it reported before it ended.
fn join_task(t: Task, platform: &dyn Platform) -> &'static str {
    t.stop.stop();
    let mut last = t.stop.activity();
    // The worker may be blocked in the kernel. Interrupt until it returns.
    while !t.handle.is_finished() {
        last = t.stop.activity();
        platform.cancel_io(&t.handle);
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = t.handle.join();
    last
}

fn drive_letter(mount: &str) -> Option<char> {
    let mut it = mount.chars();
    match (it.next(), it.next()) {
        (Some(c), Some(':')) if c.is_ascii_alphabetic() => Some(c.to_ascii_uppercase()),
        _ => None,
    }
}

/// A worker waiting to be started again.
struct Pending {
    entry: PlanEntry,
    due: Instant,
}

/// Runs until `stop`. Starts a worker per planned job, restarts workers that end, then reacts to
/// drive changes.
pub fn run(
    db_path: &Path,
    cfg: &Config,
    platform: Arc<dyn Platform>,
    worker: Arc<WorkerFn>,
    stop: &StopSignal,
    poll: Duration,
) -> Result<()> {
    run_with_backoff(db_path, cfg, platform, worker, stop, poll, &RESTART_BACKOFF)
}

/// [`run`] with the restart pauses given by the caller (tests use short ones).
pub fn run_with_backoff(
    db_path: &Path,
    cfg: &Config,
    platform: Arc<dyn Platform>,
    worker: Arc<WorkerFn>,
    stop: &StopSignal,
    poll: Duration,
    backoff: &[Duration],
) -> Result<()> {
    // Another writer (a `tachyon index` run, a long load from the last start that is still
    // committing) can hold the lock for a while. Wait for it rather than end the service.
    let halt = || stop.is_stopped();
    let mut conn = retry_busy_for(STARTUP_WAIT, &halt, || {
        let mut c = open_writer(db_path, cfg.busy_timeout_ms)?;
        crate::migrate::ensure_fts_names(&mut c)?;
        crate::migrate::ensure_fts_keyed(&mut c)?;
        Ok(c)
    })?;
    beat(&conn, Utc::now().timestamp());
    let mut sup = Supervisor::new(worker);
    // Whatever ends the loop, workers are stopped and joined before `run` returns.
    let outcome = supervise(
        db_path,
        &mut conn,
        &mut sup,
        cfg,
        platform.as_ref(),
        stop,
        poll,
        backoff,
    );
    let stop_asked = Instant::now();
    let took = sup.shutdown(platform.as_ref());
    // Readers stop treating the index as live at once instead of after HEARTBEAT_FRESH.
    beat(&conn, 0);
    // A service must stop within the wait hint it reports (15 s), so the stop time of each
    // worker is kept where `tachyon status` and support can read it. The phase says what the
    // worker was doing when the stop arrived.
    let detail = took
        .iter()
        .map(|(mount, d, doing)| {
            let phase = list_volumes(&conn)
                .ok()
                .and_then(|vs| {
                    vs.into_iter()
                        .find(|v| task_key(&v.mount) == task_key(mount))
                })
                .and_then(|v| {
                    tachyon_core::db::get_meta(&conn, &format!("volume.{}.phase", v.id))
                        .ok()
                        .flatten()
                })
                .unwrap_or_else(|| "-".to_string());
            format!("{mount} {} ms ({phase}; {doing})", d.as_millis())
        })
        .collect::<Vec<_>>()
        .join(", ");
    let _ = record_event(
        &conn,
        Utc::now().timestamp(),
        None,
        "shutdown",
        &format!(
            "workers stopped in {} ms: {detail}",
            stop_asked.elapsed().as_millis()
        ),
    );
    if let Err(e) = &outcome {
        let _ = record_event(
            &conn,
            Utc::now().timestamp(),
            None,
            "error",
            &format!("indexer stopped: {e}"),
        );
    }
    outcome
}

/// How long the supervisor waits for the write lock at start before it gives up.
pub const STARTUP_WAIT: Duration = Duration::from_secs(10 * 60);

/// Writes the heartbeat, waiting a few seconds for the lock at most. A missed beat is harmless
/// while the next one lands within HEARTBEAT_FRESH.
fn beat(conn: &rusqlite::Connection, now: i64) {
    let _ = retry_busy_for(Duration::from_secs(5), &|| false, || {
        write_heartbeat(conn, now)
    });
}

/// Runs a supervisor bookkeeping write. A database that stays busy past the retry window is
/// logged and skipped: the drive workers keep running, and the write happens again on the next
/// change. Ending the supervisor here would stop the service over a lock another writer holds.
fn soft(what: &str, stop: &StopSignal, f: impl FnMut() -> Result<()>) {
    if let Err(e) = retry_busy(&|| stop.is_stopped(), f) {
        eprintln!("tachyon-idx: {what} skipped: {e}");
    }
}

fn request_mtime(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

#[allow(clippy::too_many_arguments)]
fn supervise(
    db_path: &Path,
    conn: &mut rusqlite::Connection,
    sup: &mut Supervisor,
    cfg: &Config,
    platform: &dyn Platform,
    stop: &StopSignal,
    poll: Duration,
    backoff: &[Duration],
) -> Result<()> {
    let mut drives = platform.discover();
    let mut mask = platform.drive_mask();
    soft("drive reconcile at start", stop, || {
        reconcile_at_start(conn, &drives, mask)
    });
    for entry in plan(&drives, &cfg.roots, cfg.walk_removable) {
        sup.start(entry);
    }
    let mut failures: BTreeMap<String, usize> = BTreeMap::new();
    let mut pending: BTreeMap<String, Pending> = BTreeMap::new();
    let mut early: BTreeMap<String, Instant> = BTreeMap::new();
    let request_file = tachyon_core::refresh::request_path(db_path);
    let mut seen_request = request_mtime(&request_file);
    let mut last_beat = Instant::now();

    while !stop.wait(poll) {
        if last_beat.elapsed() >= HEARTBEAT_EVERY {
            last_beat = Instant::now();
            beat(conn, Utc::now().timestamp());
        }
        let req = request_mtime(&request_file);
        if req != seen_request {
            seen_request = req;
            // A reader saw a stale answer: wake walk workers and retry failed ones now. A palette
            // that keeps getting stale answers asks every 30 s, and a USN worker that failed
            // during its load starts the load over, re-reading the whole drive. So each worker
            // gets one early retry per EARLY_RETRY_GAP; otherwise its backoff stands.
            sup.poke_all();
            let now = Instant::now();
            for (key, p) in pending.iter_mut() {
                let allowed = early
                    .get(key)
                    .is_none_or(|t: &Instant| t.elapsed() >= EARLY_RETRY_GAP);
                if allowed && p.due > now {
                    p.due = now;
                    early.insert(key.clone(), now);
                }
            }
        }
        for r in sup.reap_detailed() {
            if stop.is_stopped() {
                break;
            }
            let key = task_key(&r.entry.mount);
            let n = failures.entry(key.clone()).or_insert(0);
            if r.ran_for >= HEALTHY_RUN {
                *n = 0;
            }
            let pause = backoff
                .get(*n)
                .or(backoff.last())
                .copied()
                .unwrap_or_default();
            *n += 1;
            let reason = match &r.result {
                Err(e) => e.to_string(),
                Ok(()) => "worker ended without a stop request".to_string(),
            };
            eprintln!(
                "tachyon-idx: worker for {} ended: {reason}; restart in {}s",
                r.entry.mount,
                pause.as_secs()
            );
            soft("worker error record", stop, || {
                record_worker_error(conn, &r.entry.mount, &reason)
            });
            pending.insert(
                key,
                Pending {
                    entry: r.entry,
                    due: Instant::now() + pause,
                },
            );
        }
        let due: Vec<String> = pending
            .iter()
            .filter(|(_, p)| p.due <= Instant::now())
            .map(|(k, _)| k.clone())
            .collect();
        for key in due {
            if let Some(p) = pending.remove(&key) {
                // A drive that went away is handled by the removal path below, not restarted.
                let present = drive_letter(&p.entry.mount)
                    .is_none_or(|l| mask & (1 << (l as u32 - 'A' as u32)) != 0);
                if present {
                    sup.start(p.entry);
                }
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
            let prefix = format!("{}:", letter.to_ascii_lowercase());
            pending.retain(|k, _| !k.starts_with(&prefix));
            failures.retain(|k, _| !k.starts_with(&prefix));
            sup.stop_drive(letter, platform);
            soft("offline mark", stop, || {
                for v in list_volumes(conn)? {
                    if drive_letter(&v.mount) == Some(letter) {
                        mark_offline(conn, v.id, now)?;
                    }
                }
                Ok(())
            });
        }
        if !arrived.is_empty() {
            drives = platform.discover();
            for letter in &arrived {
                let serial = drives
                    .iter()
                    .find(|d| drive_letter(&d.mount) == Some(*letter))
                    .map(|d| d.serial);
                soft("online mark", stop, || {
                    for v in list_volumes(conn)? {
                        if drive_letter(&v.mount) == Some(*letter) {
                            let _: Arrival = mark_online(conn, v.id, serial, now)?;
                        }
                    }
                    Ok(())
                });
            }
            for entry in plan(&drives, &cfg.roots, cfg.walk_removable) {
                if drive_letter(&entry.mount).is_some_and(|l| arrived.contains(&l)) {
                    pending.remove(&task_key(&entry.mount));
                    sup.start(entry);
                }
            }
        }
    }
    Ok(())
}

/// Brings stored volumes in line with the drives present at start. The poll loop only sees changes
/// after its first mask, so drives that came or went while the supervisor was down need this:
/// an absent drive goes offline, a present drive that is flagged offline comes back, and a
/// present drive with another serial than the stored one is rebuilt.
fn reconcile_at_start(
    conn: &mut rusqlite::Connection,
    drives: &[VolumeInfo],
    mask: u32,
) -> Result<()> {
    let now = Utc::now().timestamp();
    for v in list_volumes(conn)? {
        let Some(letter) = drive_letter(&v.mount) else {
            continue;
        };
        let present = mask & (1 << (letter as u32 - 'A' as u32)) != 0;
        let offline = tachyon_core::db::get_meta(conn, &format!("volume.{}.offline", v.id))?
            .as_deref()
            == Some("1");
        if !present {
            if !offline {
                mark_offline(conn, v.id, now)?;
            }
            continue;
        }
        let live = drives
            .iter()
            .find(|d| drive_letter(&d.mount) == Some(letter))
            .map(|d| d.serial);
        let swapped = matches!((v.serial, live), (Some(old), Some(new)) if old != i64::from(new));
        if offline || swapped {
            let _: Arrival = mark_online(conn, v.id, live, now)?;
        }
    }
    Ok(())
}

/// Sets the volume of `mount` to `error` and records an `error` event. A mount with no volume row
/// yet (the worker failed before creating it) gets the event alone.
fn record_worker_error(conn: &rusqlite::Connection, mount: &str, reason: &str) -> Result<()> {
    let key = task_key(mount);
    let vol = list_volumes(conn)?
        .into_iter()
        .find(|v| task_key(&v.mount) == key)
        .map(|v| v.id);
    if let Some(id) = vol {
        conn.execute(
            "UPDATE tachyon_volumes SET state = 'error' WHERE id = ?1",
            [id],
        )
        .map_err(tachyon_core::db::map_sqlite_err)?;
    }
    record_event(conn, Utc::now().timestamp(), vol, "error", reason)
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
        let report = walk_directory_until(
            &mut conn,
            Path::new(&entry.mount),
            &opts,
            Utc::now().timestamp(),
            &|| stop.is_stopped(),
        )?;
        if report.cancelled {
            return Ok(());
        }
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
        let done = Instant::now();
        let due = done + rescan;
        loop {
            match stop.wait_or_poke(due.saturating_duration_since(Instant::now())) {
                Wake::Stopped => return Ok(()),
                Wake::Timeout => break,
                Wake::Poked if done.elapsed() >= MIN_REFRESH_GAP => break,
                Wake::Poked => {}
            }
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

/// Held for as long as this process supervises the index. Two supervisors on one machine (the
/// service and a `tachyon-idx run` console, or two consoles) would each load every drive and fight
/// over the write lock, so the second one refuses to start.
pub struct IndexerLock {
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
}

// SAFETY: a mutex handle may be closed from any thread.
unsafe impl Send for IndexerLock {}

#[cfg(windows)]
impl Drop for IndexerLock {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateMutexW and is closed once.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

/// Name of the machine-wide mutex. `Global\` reaches across sessions, so a console in a user
/// session sees the service's.
pub const INDEXER_MUTEX: &str = "Global\\TachyonIndexer";

/// Claims the one-indexer-per-machine lock.
#[cfg(windows)]
pub fn lock_single_indexer() -> Result<IndexerLock> {
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS,
    };
    use windows_sys::Win32::System::Threading::CreateMutexW;
    let name: Vec<u16> = INDEXER_MUTEX
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `name` is NUL-terminated; default security, not initially owned.
    let (h, err) = unsafe {
        let h = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        (h, GetLastError())
    };
    let taken = || {
        Error::Refused(
            "another Tachyon indexer is already running (the TachyonIdx service or a `tachyon-idx run` console)"
                .to_string(),
        )
    };
    if h.is_null() {
        // A mutex created by the LocalSystem service denies a user process.
        return Err(if err == ERROR_ACCESS_DENIED {
            taken()
        } else {
            Error::Io {
                context: "create indexer mutex",
                source: std::io::Error::from_raw_os_error(err as i32),
            }
        });
    }
    if err == ERROR_ALREADY_EXISTS {
        // SAFETY: `h` is a live handle we own.
        unsafe {
            CloseHandle(h);
        }
        return Err(taken());
    }
    Ok(IndexerLock { handle: h })
}

#[cfg(not(windows))]
pub fn lock_single_indexer() -> Result<IndexerLock> {
    Ok(IndexerLock {})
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
    use tachyon_core::db::{get_meta, get_volume, set_meta};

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
    fn a_poke_wakes_one_wait_without_stopping() {
        let s = StopSignal::new();
        let s2 = s.clone();
        let t = std::thread::spawn(move || s2.wait_or_poke(Duration::from_secs(30)));
        std::thread::sleep(Duration::from_millis(30));
        s.poke();
        assert_eq!(t.join().unwrap(), Wake::Poked);
        assert!(!s.is_stopped());
        assert_eq!(
            s.wait_or_poke(Duration::from_millis(5)),
            Wake::Timeout,
            "poke consumed"
        );
        s.stop();
        assert_eq!(s.wait_or_poke(Duration::from_secs(30)), Wake::Stopped);
    }

    #[test]
    fn a_refresh_request_retries_a_failed_worker_at_once() {
        let d = tmp("poke-retry");
        let db = d.join("sugu.sqlite");
        let c = Config {
            roots: vec![d.join("w").to_string_lossy().into_owned()],
            ..Default::default()
        };
        std::fs::create_dir_all(d.join("w")).unwrap();
        let starts = Arc::new(Mutex::new(0usize));
        let st = starts.clone();
        let worker: Arc<WorkerFn> = Arc::new(move |_e, _stop| {
            *st.lock().unwrap() += 1;
            Err(Error::Busy("scripted".into()))
        });
        let p: Arc<dyn Platform> = Arc::new(Fake {
            // Every drive letter present: on Windows the temp root sits on a drive, and a
            // worker on an absent drive is never restarted.
            mask: AtomicU32::new((1 << 26) - 1),
            drives: Mutex::new(Vec::new()),
        });
        let s = StopSignal::new();
        let (s2, d2) = (s.clone(), db.clone());
        let backoff = [Duration::from_secs(600)];
        let t = std::thread::spawn(move || {
            run_with_backoff(&d2, &c, p, worker, &s2, Duration::from_millis(10), &backoff)
        });
        let wait_for = |n: usize| {
            for _ in 0..300 {
                if *starts.lock().unwrap() >= n {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            false
        };
        assert!(wait_for(1));
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(*starts.lock().unwrap(), 1, "the 600 s backoff holds");
        assert!(tachyon_core::refresh::request(&db));
        assert!(wait_for(2), "the request cut the backoff short");
        s.stop();
        t.join().unwrap().unwrap();
        let _ = std::fs::remove_dir_all(&d);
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
    fn failed_workers_mark_the_volume_record_an_event_and_restart_with_backoff() {
        let dir = tmp("restart");
        let db = dir.join("sugu.sqlite");
        let platform = Arc::new(Fake {
            mask: AtomicU32::new(1 << 4),
            drives: Mutex::new(vec![VolumeInfo {
                mount: r"E:\".into(),
                fs_name: "exFAT".into(),
                serial: 7,
                drive_type: DriveType::Removable,
            }]),
        });
        let vid = {
            let conn = open_writer(&db, 2000).unwrap();
            let v = upsert_volume(&conn, r"E:\", Some(7), "walk", None, Some(1), "idle").unwrap();
            set_meta(&conn, &format!("volume.{v}.phase"), "live").unwrap();
            v
        };
        let cfg = Config {
            walk_removable: true,
            ..Config::default()
        };
        // Call 1 fails, call 2 returns Ok without a stop request, call 3 runs until stopped.
        let calls = Arc::new(AtomicU32::new(0));
        let starts: Arc<Mutex<Vec<std::time::Instant>>> = Arc::new(Mutex::new(Vec::new()));
        let (c2, s2) = (Arc::clone(&calls), Arc::clone(&starts));
        let worker: Arc<WorkerFn> = Arc::new(move |_e, stop| {
            s2.lock().unwrap().push(std::time::Instant::now());
            match c2.fetch_add(1, Ordering::SeqCst) {
                0 => Err(Error::Io {
                    context: "read USN journal",
                    source: std::io::Error::other("boom"),
                }),
                1 => Ok(()),
                _ => {
                    while !stop.wait(Duration::from_millis(5)) {}
                    Ok(())
                }
            }
        });
        let stop = StopSignal::new();
        let (d, c, p, s) = (db.clone(), cfg.clone(), platform.clone(), Arc::clone(&stop));
        let backoff = [Duration::from_millis(120), Duration::from_millis(240)];
        let t = std::thread::spawn(move || {
            run_with_backoff(&d, &c, p, worker, &s, Duration::from_millis(10), &backoff)
        });

        let conn = open_writer(&db, 2000).unwrap();
        let wait_for = |f: &dyn Fn() -> bool| {
            for _ in 0..400 {
                if f() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            false
        };
        assert!(wait_for(
            &|| get_volume(&conn, vid).unwrap().unwrap().state == "error"
        ));
        let (kind, detail): (String, String) = conn
            .query_row(
                "SELECT kind, detail FROM tachyon_events WHERE volume_id = ?1 ORDER BY id LIMIT 1",
                [vid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(kind, "error");
        assert!(detail.contains("boom"), "{detail}");
        assert!(wait_for(&|| calls.load(Ordering::SeqCst) == 3));
        let errors: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM tachyon_events WHERE kind = 'error' AND volume_id = ?1",
                [vid],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(errors, 2, "one event per ended worker");
        let at = starts.lock().unwrap().clone();
        assert!(at[1] - at[0] >= Duration::from_millis(120), "first pause");
        assert!(at[2] - at[1] >= Duration::from_millis(240), "second pause");
        stop.stop();
        t.join().unwrap().unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 3, "no restart after stop");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failing_bookkeeping_write_does_not_end_the_supervisor() {
        let dir = tmp("failrun");
        let db = dir.join("sugu.sqlite");
        let platform = Arc::new(Fake {
            mask: AtomicU32::new(1 << 4),
            drives: Mutex::new(vec![VolumeInfo {
                mount: r"E:\".into(),
                fs_name: "exFAT".into(),
                serial: 7,
                drive_type: DriveType::Removable,
            }]),
        });
        let cfg = Config {
            walk_removable: true,
            ..Config::default()
        };
        let running = Arc::new(AtomicU32::new(0));
        let r2 = Arc::clone(&running);
        let worker: Arc<WorkerFn> = Arc::new(move |_e, stop| {
            r2.fetch_add(1, Ordering::SeqCst);
            while !stop.wait(Duration::from_millis(5)) {}
            r2.fetch_sub(1, Ordering::SeqCst);
            Ok(())
        });
        let stop = StopSignal::new();
        let (d, c, p, s) = (db.clone(), cfg, platform.clone(), Arc::clone(&stop));
        let t = std::thread::spawn(move || run(&d, &c, p, worker, &s, Duration::from_millis(10)));
        for _ in 0..300 {
            if running.load(Ordering::SeqCst) == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(running.load(Ordering::SeqCst), 1);
        // Break the loop's next database step: a volume row on E: whose offline marking fails.
        {
            let conn = open_writer(&db, 2000).unwrap();
            upsert_volume(&conn, r"E:\", Some(7), "walk", None, Some(1), "idle").unwrap();
            conn.execute_batch(
                "CREATE TRIGGER fail_offline BEFORE UPDATE ON tachyon_volumes
                 BEGIN SELECT RAISE(ABORT, 'forced failure'); END;",
            )
            .unwrap();
        }
        platform.mask.store(0, Ordering::SeqCst);
        // The offline marking fails; the supervisor logs it and keeps polling.
        std::thread::sleep(Duration::from_millis(200));
        assert!(!t.is_finished(), "the supervisor outlived the failed write");
        stop.stop();
        let res = t.join().unwrap();
        assert!(res.is_ok(), "{res:?}");
        assert_eq!(
            running.load(Ordering::SeqCst),
            0,
            "workers were stopped and joined"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn start_reconciles_drives_that_changed_while_the_supervisor_was_down() {
        let dir = tmp("startrec");
        let db = dir.join("sugu.sqlite");
        let drive = |letter: &str, serial| VolumeInfo {
            mount: format!(r"{letter}:\"),
            fs_name: "exFAT".into(),
            serial,
            drive_type: DriveType::Removable,
        };
        // E: present again after an offline period, F: present with another disk, G: gone.
        let platform = Arc::new(Fake {
            mask: AtomicU32::new((1 << 4) | (1 << 5)),
            drives: Mutex::new(vec![drive("E", 7), drive("F", 99)]),
        });
        let (e, f, g) = {
            let conn = open_writer(&db, 2000).unwrap();
            let mk = |m: &str, serial: i64| {
                let v =
                    upsert_volume(&conn, m, Some(serial), "walk", None, Some(1), "idle").unwrap();
                conn.execute(
                    "INSERT INTO tachyon_files VALUES (?1, 9, 1, 'a.txt', 1, 'file', 1, 1, 0)",
                    [v],
                )
                .unwrap();
                v
            };
            let (e, f, g) = (mk(r"E:\", 7), mk(r"F:\", 8), mk(r"G:\", 3));
            mark_offline(&conn, e, 1).unwrap();
            (e, f, g)
        };
        let cfg = Config {
            walk_removable: true,
            ..Config::default()
        };
        let worker: Arc<WorkerFn> = Arc::new(|_e, stop| {
            while !stop.wait(Duration::from_millis(5)) {}
            Ok(())
        });
        let stop = StopSignal::new();
        let (d, c, p, s) = (db.clone(), cfg, platform.clone(), Arc::clone(&stop));
        let t = std::thread::spawn(move || run(&d, &c, p, worker, &s, Duration::from_millis(10)));
        let conn = open_writer(&db, 2000).unwrap();
        let off = |id: i64| get_meta(&conn, &format!("volume.{id}.offline")).unwrap();
        for _ in 0..300 {
            if off(e).is_none() && off(g).is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(off(e).is_none(), "E: returned, the offline flag is cleared");
        assert_eq!(off(g).as_deref(), Some("1"), "G: is absent, so offline");
        assert_eq!(get_volume(&conn, g).unwrap().unwrap().state, "stale");
        let rows = |id: i64| -> i64 {
            conn.query_row(
                "SELECT COUNT(*) FROM tachyon_files WHERE volume_id = ?1 AND frn = 9",
                [id],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(rows(e), 1, "same serial keeps its rows");
        assert_eq!(rows(f), 0, "other serial rebuilds F:");
        assert_eq!(get_volume(&conn, f).unwrap().unwrap().serial, Some(99));
        stop.stop();
        t.join().unwrap().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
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
        // Create the database before the worker starts. Two first opens racing on a new file
        // (journal mode switch, migration) can fail with Busy; the service never does that,
        // because the supervisor opens the database before it starts any worker.
        let conn = open_writer(&db, 2000).unwrap();
        let (d, c, e, s) = (db.clone(), cfg.clone(), entry.clone(), Arc::clone(&stop));
        let t =
            std::thread::spawn(move || run_walk_volume(&d, &c, &e, &s, Duration::from_secs(3600)));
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
