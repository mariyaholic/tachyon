//! Windows service control and state-continuity wrapper for `tachyon-idx`.

use rusqlite::Connection;

use tachyon_core::db::{get_meta, record_event, set_meta};
use tachyon_core::exit::{Error, Result};

pub const SERVICE_NAME: &str = "TachyonIdx";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceAction {
    Install,
    Remove,
    Start,
    Stop,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceStatus {
    pub installed: bool,
    pub running: bool,
    pub last_cursor: i64,
}

/// What the palette's status line needs to know about the service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceState {
    NotInstalled,
    Stopped,
    Running,
    Unknown,
}

/// Queries the service control manager (Windows); `Unknown` elsewhere.
#[cfg(windows)]
pub fn query_service_state() -> ServiceState {
    use windows_sys::Win32::System::Services::{
        CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus, SERVICE_QUERY_STATUS,
        SERVICE_RUNNING, SERVICE_STATUS,
    };
    const SC_MANAGER_CONNECT: u32 = 0x0001;
    let name: Vec<u16> = SERVICE_NAME
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: handles are closed on every path; buffers are valid.
    unsafe {
        let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
        if scm.is_null() {
            return ServiceState::Unknown;
        }
        let svc = OpenServiceW(scm, name.as_ptr(), SERVICE_QUERY_STATUS);
        let state = if svc.is_null() {
            ServiceState::NotInstalled
        } else {
            let mut st: SERVICE_STATUS = std::mem::zeroed();
            let r = if QueryServiceStatus(svc, &mut st) == 0 {
                ServiceState::Unknown
            } else if st.dwCurrentState == SERVICE_RUNNING {
                ServiceState::Running
            } else {
                ServiceState::Stopped
            };
            CloseServiceHandle(svc);
            r
        };
        CloseServiceHandle(scm);
        state
    }
}

#[cfg(not(windows))]
pub fn query_service_state() -> ServiceState {
    ServiceState::Unknown
}

/// Command line the service control manager launches: the quoted exe, then `service-run`.
/// The service's command line. `home` is the installing user's data folder: a service does not
/// inherit that user's `UIKA_HOME` or `LOCALAPPDATA` (as LocalSystem it would resolve to
/// `C:\Windows\System32\config\systemprofile\...`), so without it the service writes a
/// `sugu.sqlite` the palette never reads.
pub fn service_command_line(bin_path: &str, home: Option<&std::path::Path>) -> String {
    match home {
        Some(h) => format!(
            "\"{bin_path}\" service-run --home \"{}\"",
            h.display().to_string().trim_end_matches('\\')
        ),
        None => format!("\"{bin_path}\" service-run"),
    }
}

/// Abstracts service manager commands for clean unit testing and Windows `sc.exe` delegation.
pub trait ServiceManager {
    fn install(&mut self, bin_path: &str) -> Result<()>;
    fn remove(&mut self) -> Result<()>;
    fn start(&mut self) -> Result<()>;
    fn stop(&mut self) -> Result<()>;
    fn query_installed(&self) -> Result<bool>;
}

#[derive(Debug, Default)]
pub struct InMemoryServiceManager {
    pub installed: bool,
    pub running: bool,
    pub bin_path: Option<String>,
}

impl ServiceManager for InMemoryServiceManager {
    fn install(&mut self, bin_path: &str) -> Result<()> {
        self.installed = true;
        self.bin_path = Some(bin_path.to_string());
        Ok(())
    }

    fn remove(&mut self) -> Result<()> {
        self.running = false;
        self.installed = false;
        self.bin_path = None;
        Ok(())
    }

    fn start(&mut self) -> Result<()> {
        if !self.installed {
            return Err(Error::NotFound(
                "TachyonIdx service is not installed".to_string(),
            ));
        }
        self.running = true;
        Ok(())
    }

    fn stop(&mut self) -> Result<()> {
        self.running = false;
        Ok(())
    }

    fn query_installed(&self) -> Result<bool> {
        Ok(self.installed)
    }
}

pub fn apply_service_action<M: ServiceManager>(
    mgr: &mut M,
    action: ServiceAction,
    bin_path: &str,
    conn: Option<&Connection>,
    now: i64,
) -> Result<()> {
    match action {
        // The service manager did the work; the ledger note after it is best effort, so a busy
        // database never turns a done install or remove into a reported failure.
        ServiceAction::Install => {
            mgr.install(bin_path)?;
            if let Some(c) = conn {
                let _ = set_meta(c, "service_installed", "1")
                    .and_then(|()| record_event(c, now, None, "install", bin_path));
            }
        }
        ServiceAction::Remove => {
            mgr.remove()?;
            if let Some(c) = conn {
                let _ = set_meta(c, "service_installed", "0");
            }
        }
        ServiceAction::Start => mgr.start()?,
        ServiceAction::Stop => mgr.stop()?,
    }
    Ok(())
}

/// Reads the persisted USN/walk cursor across simulated service restarts / reboots.
pub fn load_resumed_cursor(conn: &Connection, volume_id: i64) -> Result<i64> {
    let key = format!("volume_{volume_id}_next_usn");
    let from_meta = get_meta(conn, &key)?
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0);
    let from_vol: i64 = conn
        .query_row(
            "SELECT next_usn FROM tachyon_volumes WHERE id = ?1",
            [volume_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    Ok(from_vol.max(from_meta))
}

/// `sc.exe` delegation. `home` is passed to the service as `--home` (see [`service_command_line`]).
#[cfg(windows)]
pub struct WindowsScmManager {
    pub home: Option<std::path::PathBuf>,
}

#[cfg(windows)]
impl ServiceManager for WindowsScmManager {
    fn install(&mut self, bin_path: &str) -> Result<()> {
        // `sc` wants `binPath=` and its value as separate arguments. The service host entry
        // point is `service-run`.
        run_sc(&[
            "create",
            SERVICE_NAME,
            "binPath=",
            &service_command_line(bin_path, self.home.as_deref()),
            "start=",
            "auto",
        ])?;
        // Restart after a crash or a failed start: 5 s, 30 s, then every 60 s; the count resets
        // after a day without failures. `failureflag` also applies the actions when the service
        // stops itself with a non-zero exit code (a supervisor that ended with an error).
        run_sc(&[
            "failure",
            SERVICE_NAME,
            "reset=",
            "86400",
            "actions=",
            "restart/5000/restart/30000/restart/60000",
        ])?;
        run_sc(&["failureflag", SERVICE_NAME, "1"])
    }

    fn remove(&mut self) -> Result<()> {
        let _ = run_sc(&["stop", SERVICE_NAME]);
        run_sc(&["delete", SERVICE_NAME])
    }

    fn start(&mut self) -> Result<()> {
        run_sc(&["start", SERVICE_NAME])
    }

    fn stop(&mut self) -> Result<()> {
        run_sc(&["stop", SERVICE_NAME])
    }

    fn query_installed(&self) -> Result<bool> {
        let out = std::process::Command::new("sc.exe")
            .args(["query", SERVICE_NAME])
            .output()
            .map_err(|source| Error::Io {
                context: "query Windows service control manager",
                source,
            })?;
        Ok(out.status.success())
    }
}

#[cfg(windows)]
fn run_sc(args: &[&str]) -> Result<()> {
    let out = std::process::Command::new("sc.exe")
        .args(args)
        .output()
        .map_err(|source| Error::Io {
            context: "invoke sc.exe",
            source,
        })?;
    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        Err(Error::Unsupported(format!(
            "Windows service operation {:?} failed: {} {}",
            args,
            stdout.trim(),
            stderr.trim()
        )))
    }
}

#[cfg(windows)]
pub use host::run_service_dispatcher;

/// Service entry point (`tachyon-idx service-run`): `StartServiceCtrlDispatcherW`, stop and
/// shutdown controls, and the supervisor on its own thread.
#[cfg(windows)]
mod host {
    use std::ffi::c_void;
    use std::path::PathBuf;
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
    use std::sync::{Arc, OnceLock};

    use windows_sys::Win32::System::Services::{
        RegisterServiceCtrlHandlerExW, SetServiceStatus, StartServiceCtrlDispatcherW,
        SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_CONTROL_INTERROGATE,
        SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_RUNNING, SERVICE_START_PENDING,
        SERVICE_STATUS, SERVICE_STOPPED, SERVICE_STOP_PENDING, SERVICE_TABLE_ENTRYW,
        SERVICE_WIN32_OWN_PROCESS,
    };

    use tachyon_core::config::Config;
    use tachyon_core::exit::{Error, Result};

    use super::SERVICE_NAME;
    use crate::supervisor::{
        default_worker, lock_single_indexer, run, RealPlatform, StopSignal, DRIVE_POLL,
    };

    const NO_ERROR: u32 = 0;
    /// `dwWin32ExitCode` that says the failure code is in `dwServiceSpecificExitCode`.
    const ERROR_SERVICE_SPECIFIC_ERROR: u32 = 1066;
    /// Service-specific exit code when the supervisor ended with an error or panicked.
    const EXIT_SUPERVISOR_FAILED: u32 = 1;
    const ERROR_CALL_NOT_IMPLEMENTED: u32 = 120;
    const ERROR_FAILED_SERVICE_CONTROLLER_CONNECT: i32 = 1063;

    static CONTEXT: OnceLock<(PathBuf, Config)> = OnceLock::new();
    static STOP: OnceLock<Arc<StopSignal>> = OnceLock::new();
    static STATUS_HANDLE: AtomicUsize = AtomicUsize::new(0);
    static STATE: AtomicU32 = AtomicU32::new(SERVICE_START_PENDING);

    fn wide_name() -> Vec<u16> {
        SERVICE_NAME
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect()
    }

    fn report(state: u32, accepted: u32, wait_hint: u32) {
        report_exit(state, accepted, wait_hint, NO_ERROR, 0);
    }

    fn report_exit(state: u32, accepted: u32, wait_hint: u32, win32_exit: u32, specific: u32) {
        STATE.store(state, Ordering::SeqCst);
        let status = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: accepted,
            dwWin32ExitCode: win32_exit,
            dwServiceSpecificExitCode: specific,
            dwCheckPoint: 0,
            dwWaitHint: wait_hint,
        };
        let handle = STATUS_HANDLE.load(Ordering::SeqCst) as *mut c_void;
        if !handle.is_null() {
            // SAFETY: `handle` came from RegisterServiceCtrlHandlerExW and `status` is valid.
            unsafe {
                SetServiceStatus(handle, &status);
            }
        }
    }

    unsafe extern "system" fn ctrl_handler(
        control: u32,
        _event: u32,
        _data: *mut c_void,
        _ctx: *mut c_void,
    ) -> u32 {
        match control {
            SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
                report(SERVICE_STOP_PENDING, 0, 15_000);
                if let Some(stop) = STOP.get() {
                    stop.stop();
                }
                NO_ERROR
            }
            SERVICE_CONTROL_INTERROGATE => {
                let state = STATE.load(Ordering::SeqCst);
                let accepted = if state == SERVICE_RUNNING {
                    SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
                } else {
                    0
                };
                report(state, accepted, 0);
                NO_ERROR
            }
            _ => ERROR_CALL_NOT_IMPLEMENTED,
        }
    }

    unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
        // The stop signal exists before the handler is registered, so a STOP control that
        // arrives right after registration finds it.
        let stop = StopSignal::new();
        let _ = STOP.set(Arc::clone(&stop));
        let name = wide_name();
        // SAFETY: `name` is NUL-terminated; the handler is a valid extern fn.
        let handle =
            unsafe { RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(ctrl_handler), null_mut()) };
        if handle.is_null() {
            return;
        }
        STATUS_HANDLE.store(handle as usize, Ordering::SeqCst);
        report(SERVICE_START_PENDING, 0, 10_000);

        let Some((db, cfg)) = CONTEXT.get() else {
            report(SERVICE_STOPPED, 0, 0);
            return;
        };
        let (db, cfg, stop2) = (db.clone(), cfg.clone(), Arc::clone(&stop));
        let worker = std::thread::spawn(move || {
            let _lock = match lock_single_indexer() {
                Ok(l) => l,
                Err(e) => {
                    eprintln!("tachyon-idx: {e}");
                    return false;
                }
            };
            let w = default_worker(&db, &cfg);
            let res = run(&db, &cfg, Arc::new(RealPlatform), w, &stop2, DRIVE_POLL);
            if let Err(e) = &res {
                eprintln!("tachyon-idx: supervisor ended: {e}");
            }
            res.is_ok()
        });
        report(
            SERVICE_RUNNING,
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN,
            0,
        );
        // A supervisor that ends by itself (database error) or panics is a failure: report a
        // service-specific exit code so the SCM's recovery actions apply and `sc query` shows it.
        let ok = worker.join().unwrap_or(false);
        if ok {
            report(SERVICE_STOPPED, 0, 0);
        } else {
            report_exit(
                SERVICE_STOPPED,
                0,
                0,
                ERROR_SERVICE_SPECIFIC_ERROR,
                EXIT_SUPERVISOR_FAILED,
            );
        }
    }

    /// Blocks until the service stops. Fails with `Unsupported` when started from a console.
    pub fn run_service_dispatcher(db_path: PathBuf, cfg: Config) -> Result<()> {
        let _ = CONTEXT.set((db_path, cfg));
        let mut name = wide_name();
        let table = [
            SERVICE_TABLE_ENTRYW {
                lpServiceName: name.as_mut_ptr(),
                lpServiceProc: Some(service_main),
            },
            SERVICE_TABLE_ENTRYW {
                lpServiceName: null_mut(),
                lpServiceProc: None,
            },
        ];
        // SAFETY: `table` is a NULL-terminated array that outlives the call.
        let ok = unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_FAILED_SERVICE_CONTROLLER_CONNECT) {
                return Err(Error::Unsupported(
                    "service-run must be started by the service control manager; use `tachyon-idx run` in a console"
                        .to_string(),
                ));
            }
            return Err(Error::Io {
                context: "StartServiceCtrlDispatcherW",
                source: err,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod command_tests {
    use super::*;

    #[test]
    fn service_command_line_quotes_the_path_and_adds_service_run() {
        let line = service_command_line("C:/Program Files/Uika/tachyon-idx.exe", None);
        assert_eq!(
            line,
            "\"C:/Program Files/Uika/tachyon-idx.exe\" service-run"
        );
        let home = std::path::Path::new(r"C:\Users\Maria\AppData\Local\uika\");
        assert_eq!(
            service_command_line(r"C:\bin\tachyon-idx.exe", Some(home)),
            r#""C:\bin\tachyon-idx.exe" service-run --home "C:\Users\Maria\AppData\Local\uika""#,
            "no trailing backslash before the closing quote: it would escape it"
        );
    }
}
