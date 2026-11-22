//! Starts indexing in the background and tracks retry deadlines.

use chrono::Utc;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use tachyon_core::disks::{order_disks, DiskInfo};

/// Lists fixed disks with their drive roots, labels, and capacities.
#[cfg(windows)]
pub fn discover_fixed_disks() -> Vec<DiskInfo> {
    use std::ptr::null_mut;
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    };

    const DRIVE_FIXED: u32 = 3;

    let system = system_drive();
    // SAFETY: GetLogicalDrives takes no pointers.
    let drives = unsafe { GetLogicalDrives() };
    let mut disks = Vec::new();
    for (index, letter) in (b'A'..=b'Z').enumerate() {
        if drives & (1 << index) == 0 {
            continue;
        }
        let wide = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
        // SAFETY: The drive root is NUL-terminated.
        if unsafe { GetDriveTypeW(wide.as_ptr()) } != DRIVE_FIXED {
            continue;
        }

        let mut label = [0u16; 261];
        let mut total_bytes = 0;
        // SAFETY: The buffers are valid for their stated lengths. The APIs accept null for unused outputs.
        let (has_label, has_size) = unsafe {
            (
                GetVolumeInformationW(
                    wide.as_ptr(),
                    label.as_mut_ptr(),
                    label.len() as u32,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    0,
                ) != 0,
                GetDiskFreeSpaceExW(wide.as_ptr(), null_mut(), &mut total_bytes, null_mut()) != 0,
            )
        };
        let label = if has_label {
            let len = label
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(label.len());
            String::from_utf16_lossy(&label[..len])
        } else {
            String::new()
        };
        let letter = char::from(letter);
        let root = format!("{letter}:\\");
        disks.push(DiskInfo {
            letter,
            is_system: is_system_drive(&root, &system),
            root,
            label,
            total_bytes: has_size.then_some(total_bytes),
        });
    }
    order_disks(disks)
}

#[cfg(not(windows))]
pub fn discover_fixed_disks() -> Vec<DiskInfo> {
    order_disks(vec![DiskInfo {
        letter: 'C',
        root: "/".to_owned(),
        label: "System".to_owned(),
        total_bytes: None,
        is_system: true,
    }])
}

#[cfg(windows)]
fn system_drive() -> String {
    std::env::var("SystemDrive")
        .ok()
        .filter(|drive| !drive.trim().is_empty())
        .unwrap_or_else(|| "C:".to_owned())
}

#[cfg(windows)]
fn is_system_drive(root: &str, system: &str) -> bool {
    root.trim_end_matches(['\\', '/'])
        .eq_ignore_ascii_case(system.trim().trim_end_matches(['\\', '/']))
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum IndexJobState {
    #[default]
    Idle,
    Indexing {
        attempt: u32,
        detail: String,
    },
    Succeeded {
        finished_at: i64,
    },
    Failed {
        attempt: u32,
        manual: bool,
        message: String,
        next_retry_at: Option<i64>,
    },
}

pub const MAX_AUTO_ATTEMPTS: u32 = 3;
const RETRY_DELAYS_SECS: [i64; MAX_AUTO_ATTEMPTS as usize] = [5, 15, 45];

/// Looks up the backoff for a one-based attempt number.
pub fn retry_delay_secs(attempt: u32) -> Option<i64> {
    let index = attempt.checked_sub(1)? as usize;
    RETRY_DELAYS_SECS.get(index).copied()
}

#[derive(Clone)]
pub struct IndexManager {
    inner: Arc<Inner>,
}

type Runner = dyn Fn(&Path, Option<&str>, bool) -> Result<(), String> + Send + Sync;

struct Inner {
    job: Mutex<Job>,
    run: Box<Runner>,
    now: Box<dyn Fn() -> i64 + Send + Sync>,
}

#[derive(Default)]
struct Job {
    state: IndexJobState,
    disk: Option<String>,
}

enum Start<'a> {
    Requested { disk: Option<&'a str>, manual: bool },
    Automatic,
    Retry,
}

impl Default for IndexManager {
    fn default() -> Self {
        Self::new()
    }
}

impl IndexManager {
    pub fn new() -> Self {
        Self::with_runner(run_indexer, || Utc::now().timestamp())
    }

    fn with_runner(
        run: impl Fn(&Path, Option<&str>, bool) -> Result<(), String> + Send + Sync + 'static,
        now: impl Fn() -> i64 + Send + Sync + 'static,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                job: Mutex::new(Job::default()),
                run: Box::new(run),
                now: Box::new(now),
            }),
        }
    }

    pub fn state(&self) -> IndexJobState {
        self.inner.lock_job().state.clone()
    }

    pub fn is_running(&self) -> bool {
        matches!(self.inner.lock_job().state, IndexJobState::Indexing { .. })
    }

    pub fn active_disk(&self) -> Option<String> {
        let job = self.inner.lock_job();
        match job.state {
            IndexJobState::Indexing { .. } => job.disk.clone(),
            _ => None,
        }
    }

    pub fn trigger_manual(&self, home: &Path) -> bool {
        self.start(
            home,
            Start::Requested {
                disk: None,
                manual: true,
            },
        )
    }

    /// Starts a disk job when the manager is free. Manual requests rebuild walk indexes.
    pub fn trigger_disk(&self, home: &Path, root: &str, manual: bool) -> bool {
        !root.is_empty()
            && self.start(
                home,
                Start::Requested {
                    disk: Some(root),
                    manual,
                },
            )
    }

    pub fn maybe_auto_start(&self, home: &Path, db_ready: bool) -> bool {
        !db_ready && self.start(home, Start::Automatic)
    }

    pub fn poll_retry(&self, home: &Path) -> bool {
        self.start(home, Start::Retry)
    }

    fn start(&self, home: &Path, start: Start<'_>) -> bool {
        let mut job = self.inner.lock_job();
        let (attempt, manual, disk) = match (start, &job.state) {
            (_, IndexJobState::Indexing { .. }) => return false,
            (Start::Requested { disk, manual }, _) => (1, manual, disk.map(str::to_owned)),
            (Start::Automatic, IndexJobState::Idle) => (1, false, None),
            (
                Start::Retry,
                IndexJobState::Failed {
                    attempt,
                    manual,
                    next_retry_at: Some(deadline),
                    ..
                },
            ) if (self.inner.now)() >= *deadline => (attempt + 1, *manual, job.disk.clone()),
            _ => return false,
        };
        job.state = IndexJobState::Indexing {
            attempt,
            detail: format!("Indexing {}", disk.as_deref().unwrap_or("files")),
        };
        job.disk.clone_from(&disk);
        drop(job);

        let home = home.to_owned();
        let inner = Arc::clone(&self.inner);
        let worker = thread::Builder::new()
            .name("tachyon-reindex".to_owned())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    (inner.run)(&home, disk.as_deref(), manual)
                }));
                let result = outcome.unwrap_or_else(|_| {
                    Err("The indexing worker stopped unexpectedly.".to_owned())
                });
                inner.finish(attempt, manual, result);
            });
        if let Err(err) = worker {
            self.inner.finish(
                attempt,
                manual,
                Err(format!("Could not start the indexing worker. {err}")),
            );
            return false;
        }
        true
    }
}

impl Inner {
    fn lock_job(&self) -> MutexGuard<'_, Job> {
        self.job.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn finish(&self, attempt: u32, manual: bool, result: Result<(), String>) {
        let finished_at = (self.now)();
        self.lock_job().state = match result {
            Ok(()) => IndexJobState::Succeeded { finished_at },
            Err(message) => IndexJobState::Failed {
                attempt,
                manual,
                message,
                next_retry_at: retry_delay_secs(attempt)
                    .filter(|_| attempt < MAX_AUTO_ATTEMPTS)
                    .map(|delay| finished_at + delay),
            },
        };
    }
}

fn run_indexer(home: &Path, disk: Option<&str>, manual: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        use tachyon_idx::service::{
            query_service_state, ServiceManager, ServiceState, WindowsScmManager,
        };

        let mut service = query_service_state();
        if service == ServiceState::Stopped {
            service = if (WindowsScmManager { home: None }).start().is_ok() {
                ServiceState::Running
            } else {
                query_service_state()
            };
        }
        match service {
            ServiceState::Running => {
                let db = tachyon_core::paths::Paths::from_home(home.to_owned()).db;
                if db.is_file() {
                    tachyon_core::refresh::request(&db);
                    return Ok(());
                }
                return Err(
                    "TachyonIdx service is running and creating the index. Retrying shortly."
                        .to_string(),
                );
            }
            ServiceState::Unknown => {
                return Err(
                    "Could not determine whether the TachyonIdx service is running. Retrying shortly."
                        .to_string(),
                );
            }
            ServiceState::NotInstalled | ServiceState::Stopped => {}
        }
    }

    let exe_name = if cfg!(windows) {
        "tachyon-idx.exe"
    } else {
        "tachyon-idx"
    };
    let exe = std::env::current_exe()
        .ok()
        .map(|path| path.with_file_name(exe_name))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from(exe_name));

    let root = match disk {
        Some(root) => PathBuf::from(root),
        None => {
            let profile_var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
            std::env::var_os(profile_var)
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
                .ok_or_else(|| {
                    format!("Could not find the user profile. {profile_var} is unset or empty.")
                })?
        }
    };

    let mut command = Command::new(&exe);
    command
        .env("UIKA_HOME", home)
        .args(["index", "--walk"])
        .arg(root);
    if manual {
        command.arg("--rebuild");
    }
    let output = indexer_output(&exe, &mut command)?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = stderr.trim();
    let status = output.status;
    if stderr.is_empty() {
        Err(format!("Tachyon indexing failed ({status})."))
    } else {
        Err(format!("Tachyon indexing failed ({status}).\n{stderr}"))
    }
}

fn indexer_output(exe: &Path, command: &mut Command) -> Result<Output, String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
        .output()
        .map_err(|err| format!("Could not launch {}. {err}", exe.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    const TIMEOUT: Duration = Duration::from_secs(5);

    fn manager_with_clock(
        run: impl Fn(&Path, Option<&str>, bool) -> Result<(), String> + Send + Sync + 'static,
    ) -> (IndexManager, Arc<AtomicI64>) {
        let clock = Arc::new(AtomicI64::new(100));
        let now = Arc::clone(&clock);
        (
            IndexManager::with_runner(run, move || now.load(Ordering::SeqCst)),
            clock,
        )
    }

    fn finished_state(manager: &IndexManager) -> IndexJobState {
        let deadline = Instant::now() + TIMEOUT;
        while manager.is_running() {
            assert!(Instant::now() < deadline, "indexing worker timed out");
            thread::sleep(Duration::from_millis(1));
        }
        manager.state()
    }

    fn failed(attempt: u32, next_retry_at: Option<i64>, manual: bool) -> IndexJobState {
        IndexJobState::Failed {
            attempt,
            manual,
            message: "Indexer could not open the database".to_owned(),
            next_retry_at,
        }
    }

    #[test]
    fn retry_delays_are_one_based() {
        assert_eq!(retry_delay_secs(0), None);
        assert_eq!(retry_delay_secs(1), Some(5));
        assert_eq!(retry_delay_secs(2), Some(15));
        assert_eq!(retry_delay_secs(3), Some(45));
        assert_eq!(retry_delay_secs(4), None);
        assert_eq!(retry_delay_secs(u32::MAX), None);
    }

    #[test]
    fn automatic_start_checks_db_and_runs_once() {
        let calls = Arc::new(AtomicU32::new(0));
        let count = Arc::clone(&calls);
        let (manager, _) = manager_with_clock(move |_, disk, manual| {
            assert_eq!(disk, None);
            assert!(!manual);
            count.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        let home = Path::new("data");
        assert_eq!(manager.state(), IndexJobState::Idle);
        assert!(!manager.maybe_auto_start(home, true));
        assert!(!manager.poll_retry(home));
        assert!(manager.maybe_auto_start(home, false));
        assert_eq!(
            finished_state(&manager),
            IndexJobState::Succeeded { finished_at: 100 }
        );
        assert!(!manager.maybe_auto_start(home, false));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn retries_start_at_the_deadline_and_stop_at_the_attempt_limit() {
        let (manager, clock) =
            manager_with_clock(|_, _, _| Err("Indexer could not open the database".into()));
        let home = Path::new("data");
        assert!(manager.maybe_auto_start(home, false));
        assert_eq!(finished_state(&manager), failed(1, Some(105), false));
        assert!(!manager.maybe_auto_start(home, false));
        clock.store(104, Ordering::SeqCst);
        assert!(!manager.poll_retry(home));
        clock.store(105, Ordering::SeqCst);
        assert!(manager.poll_retry(home));
        assert_eq!(finished_state(&manager), failed(2, Some(120), false));
        clock.store(119, Ordering::SeqCst);
        assert!(!manager.poll_retry(home));
        clock.store(120, Ordering::SeqCst);
        assert!(manager.poll_retry(home));
        assert_eq!(finished_state(&manager), failed(3, None, false));
        clock.store(1_000, Ordering::SeqCst);
        assert!(!manager.poll_retry(home));
    }

    #[test]
    fn manual_start_resets_the_attempt_count_and_runs_immediately() {
        let (manager, clock) =
            manager_with_clock(|_, _, _| Err("Indexer could not open the database".into()));
        let home = Path::new("data");
        assert!(manager.maybe_auto_start(home, false));
        assert_eq!(finished_state(&manager), failed(1, Some(105), false));
        clock.store(105, Ordering::SeqCst);
        assert!(manager.poll_retry(home));
        assert_eq!(finished_state(&manager), failed(2, Some(120), false));
        assert!(manager.trigger_manual(home));
        assert_eq!(finished_state(&manager), failed(1, Some(110), true));
    }

    #[test]
    fn an_in_flight_job_blocks_other_starts() {
        let (done_tx, done_rx) = mpsc::channel();
        let done_rx = Mutex::new(done_rx);
        let (manager, _) = manager_with_clock(move |home, disk, manual| {
            assert_eq!(home, Path::new("data"));
            assert_eq!(disk, None);
            assert!(manual);
            assert_eq!(thread::current().name(), Some("tachyon-reindex"));
            done_rx.lock().unwrap().recv_timeout(TIMEOUT).unwrap();
            Ok(())
        });
        let home = Path::new("data");
        assert!(manager.trigger_manual(home));
        assert!(manager.is_running());
        assert!(matches!(
            manager.state(),
            IndexJobState::Indexing { attempt: 1, .. }
        ));
        assert!(!manager.clone().trigger_manual(home));
        assert!(!manager.maybe_auto_start(home, false));
        assert!(!manager.poll_retry(home));
        done_tx.send(()).unwrap();
        assert_eq!(
            finished_state(&manager),
            IndexJobState::Succeeded { finished_at: 100 }
        );
    }

    #[test]
    fn disk_retry_preserves_the_selected_root_and_manual_flag() {
        let (done_tx, done_rx) = mpsc::channel();
        let done_rx = Mutex::new(done_rx);
        let (manager, clock) = manager_with_clock(move |_, disk, manual| {
            assert_eq!(disk, Some(r"D:\"));
            assert!(manual);
            done_rx.lock().unwrap().recv_timeout(TIMEOUT).unwrap()
        });
        let home = Path::new("data");
        assert!(manager.trigger_disk(home, r"D:\", true));
        assert_eq!(manager.active_disk().as_deref(), Some(r"D:\"));
        assert!(!manager.trigger_disk(home, r"E:\", false));
        done_tx
            .send(Err("Indexer could not open the database".into()))
            .unwrap();
        assert_eq!(finished_state(&manager), failed(1, Some(105), true));
        assert_eq!(manager.active_disk(), None);

        clock.store(105, Ordering::SeqCst);
        assert!(manager.poll_retry(home));
        assert_eq!(manager.active_disk().as_deref(), Some(r"D:\"));
        done_tx.send(Ok(())).unwrap();
        assert_eq!(
            finished_state(&manager),
            IndexJobState::Succeeded { finished_at: 105 }
        );
        assert_eq!(manager.active_disk(), None);
    }

    #[test]
    fn a_worker_panic_leaves_the_job_retryable() {
        let calls = AtomicU32::new(0);
        let (manager, clock) = manager_with_clock(move |_, _, manual| {
            assert_ne!(calls.fetch_add(1, Ordering::SeqCst), 0, "indexer panic");
            assert!(manual);
            Ok(())
        });
        let home = Path::new("data");
        assert!(manager.trigger_manual(home));
        assert_eq!(
            finished_state(&manager),
            IndexJobState::Failed {
                attempt: 1,
                manual: true,
                message: "The indexing worker stopped unexpectedly.".to_owned(),
                next_retry_at: Some(105),
            }
        );
        clock.store(105, Ordering::SeqCst);
        assert!(manager.poll_retry(home));
        assert_eq!(
            finished_state(&manager),
            IndexJobState::Succeeded { finished_at: 105 }
        );
    }
}
