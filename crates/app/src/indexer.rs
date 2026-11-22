//! Starts indexing in the background and tracks retry deadlines.

use chrono::Utc;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;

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

type Runner = dyn Fn(&Path, bool) -> Result<(), String> + Send + Sync;

struct Inner {
    state: Mutex<IndexJobState>,
    running: AtomicBool,
    run: Box<Runner>,
    now: Box<dyn Fn() -> i64 + Send + Sync>,
}

enum Start {
    Manual,
    Automatic,
    Retry,
}

struct InFlight<'a>(&'a AtomicBool);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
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
        run: impl Fn(&Path, bool) -> Result<(), String> + Send + Sync + 'static,
        now: impl Fn() -> i64 + Send + Sync + 'static,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(IndexJobState::Idle),
                running: AtomicBool::new(false),
                run: Box::new(run),
                now: Box::new(now),
            }),
        }
    }

    pub fn state(&self) -> IndexJobState {
        self.inner.lock_state().clone()
    }

    pub fn is_running(&self) -> bool {
        self.inner.running.load(Ordering::Acquire)
    }

    pub fn trigger_manual(&self, home: &Path) -> bool {
        self.start(home, Start::Manual)
    }

    pub fn maybe_auto_start(&self, home: &Path, db_ready: bool) -> bool {
        !db_ready && self.start(home, Start::Automatic)
    }

    pub fn poll_retry(&self, home: &Path) -> bool {
        self.start(home, Start::Retry)
    }

    fn start(&self, home: &Path, start: Start) -> bool {
        let mut state = self.inner.lock_state();
        let (attempt, manual) = match (start, &*state) {
            // Every attempt leaves Idle permanently, so automatic startup can happen once.
            (Start::Manual, _) => (1, true),
            (Start::Automatic, IndexJobState::Idle) => (1, false),
            (
                Start::Retry,
                IndexJobState::Failed {
                    attempt,
                    manual,
                    next_retry_at: Some(deadline),
                    ..
                },
            ) if (self.inner.now)() >= *deadline => (attempt + 1, *manual),
            _ => return false,
        };
        if self
            .inner
            .running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }
        *state = IndexJobState::Indexing {
            attempt,
            detail: "Indexing files".to_owned(),
        };
        drop(state);

        let home = home.to_owned();
        let inner = Arc::clone(&self.inner);
        let worker = thread::Builder::new()
            .name("tachyon-reindex".to_owned())
            .spawn(move || {
                let guard = InFlight(&inner.running);
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    (inner.run)(&home, manual)
                }));
                let result = outcome.unwrap_or_else(|_| {
                    Err("The indexing worker stopped unexpectedly.".to_owned())
                });
                inner.finish(attempt, manual, result, guard);
            });
        if let Err(err) = worker {
            self.inner.finish(
                attempt,
                manual,
                Err(format!("Could not start the indexing worker. {err}")),
                InFlight(&self.inner.running),
            );
            return false;
        }
        true
    }
}

impl Inner {
    fn lock_state(&self) -> MutexGuard<'_, IndexJobState> {
        self.state.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn finish(&self, attempt: u32, manual: bool, result: Result<(), String>, guard: InFlight<'_>) {
        let finished_at = (self.now)();
        let mut state = self.lock_state();
        *state = match result {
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
        drop(guard);
    }
}

fn run_indexer(home: &Path, manual: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        use tachyon_idx::service::{
            query_service_state, ServiceManager, ServiceState, WindowsScmManager,
        };

        let service = query_service_state();
        if service == ServiceState::Stopped && (WindowsScmManager { home: None }).start().is_ok() {
            return Ok(());
        }
        if service == ServiceState::Running
            || (service == ServiceState::Stopped && query_service_state() == ServiceState::Running)
        {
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
    }

    let profile_var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let root = std::env::var_os(profile_var)
        .filter(|path| !path.is_empty())
        .ok_or_else(|| {
            format!("Could not find the user profile. {profile_var} is unset or empty.")
        })?;
    let exe_name = if cfg!(windows) {
        "tachyon-idx.exe"
    } else {
        "tachyon-idx"
    };
    let exe = std::env::current_exe()
        .ok()
        .map(|path| path.with_file_name(exe_name))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("tachyon-idx"));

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
    use std::sync::atomic::{AtomicI64, AtomicU32};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    const TIMEOUT: Duration = Duration::from_secs(5);

    fn manager_with_clock(
        run: impl Fn(&Path, bool) -> Result<(), String> + Send + Sync + 'static,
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
        let (manager, _) = manager_with_clock(move |_, manual| {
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
            manager_with_clock(|_, _| Err("Indexer could not open the database".into()));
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
            manager_with_clock(|_, _| Err("Indexer could not open the database".into()));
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
        let (manager, _) = manager_with_clock(move |home, manual| {
            assert_eq!(home, Path::new("data"));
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
    fn a_worker_panic_leaves_the_job_retryable() {
        let calls = AtomicU32::new(0);
        let (manager, clock) = manager_with_clock(move |_, manual| {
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
