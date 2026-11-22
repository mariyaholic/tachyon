//! Update checks and verified installer downloads from GitHub Releases.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use tachyon_core::config::Config;
use tachyon_core::exit::{Error, Result};
use tachyon_core::paths::Paths;
use tachyon_core::ui_db::UiLedger;
use tachyon_core::update::{
    available_update, current_version, should_auto_check, AvailableUpdate, SemVer, UpdateCheckMode,
    UpdateInstallPhase, UpdateState, DAILY_ERROR_BACKOFF_SECS, ERROR_BACKOFF_SECS,
};

pub const INSTALLER_ARGS: &[&str] = &[
    "/VERYSILENT",
    "/SUPPRESSMSGBOXES",
    "/NORESTART",
    "/NORESTARTAPPLICATIONS",
];

static CHECK_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static INSTALL_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static INSTALL_ATTEMPT: Mutex<InstallAttempt> = Mutex::new(InstallAttempt {
    number: 0,
    installing_since: None,
});
const INSTALL_RETRY_AFTER: Duration = Duration::from_secs(3 * 60);

struct InstallAttempt {
    number: u64,
    installing_since: Option<Instant>,
}

impl InstallAttempt {
    fn retry_due(&self, now: Instant) -> bool {
        self.installing_since
            .is_some_and(|start| now.saturating_duration_since(start) > INSTALL_RETRY_AFTER)
    }
}

struct InFlightGuard;

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        CHECK_IN_FLIGHT.store(false, Ordering::Release);
    }
}

struct InstallGuard<'a> {
    armed: bool,
    attempt: u64,
    phase: &'a Mutex<UpdateInstallPhase>,
}

impl Drop for InstallGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            report_install_phase(
                self.attempt,
                self.phase,
                UpdateInstallPhase::Error("update worker panicked".to_string()),
            );
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCheckOutcome {
    pub current: SemVer,
    pub latest: SemVer,
    pub release_url: String,
    pub available: Option<AvailableUpdate>,
}

/// Checks GitHub Releases once via a single `HEAD` request with redirects disabled.
#[cfg(windows)]
pub fn check_latest_release() -> Result<(SemVer, String)> {
    winhttp::head_latest_release()
}

#[cfg(not(windows))]
pub fn check_latest_release() -> Result<(SemVer, String)> {
    Err(Error::Unsupported(
        "update check is only available on Windows".to_string(),
    ))
}

/// Runs a `HEAD` check immediately and saves the outcome in `tachyon-ui.sqlite`.
pub fn run_manual_check(ui_db_path: &Path) -> Result<UpdateCheckOutcome> {
    let now = Utc::now().timestamp();
    let ledger = UiLedger::open(ui_db_path)?;
    match check_latest_release() {
        Ok((latest, release_url)) => {
            let latest_str = latest.to_string();
            ledger.record_update_check_success(now, &latest_str, &release_url)?;
            let state = ledger.read_update_state()?;
            let current = current_version();
            let available = available_update(current, &state);
            Ok(UpdateCheckOutcome {
                current,
                latest,
                release_url,
                available,
            })
        }
        Err(err) => {
            let home = ui_db_path.parent().unwrap_or_else(|| Path::new(""));
            let mode = Config::load(&Paths::from_home(home.to_path_buf()).config)
                .map(|cfg| cfg.update_check)
                .unwrap_or_default();
            let _ = record_check_error(&ledger, now, mode);
            Err(err)
        }
    }
}

/// Reads cached update availability from `tachyon-ui.sqlite` without touching the network.
pub fn cached_available_update(ledger: Option<&UiLedger>) -> Option<AvailableUpdate> {
    let state = ledger.and_then(|l| l.read_update_state().ok())?;
    available_update(current_version(), &state)
}

/// Starts a single `HEAD` check on a worker thread when the Daily or Weekly policy is due.
pub fn spawn_if_due(ui_db_path: &Path, cfg: &Config, cached_state: &UpdateState) {
    let now = Utc::now().timestamp();
    let mode = cfg.update_check;
    if !should_auto_check(mode, cached_state, now) {
        return;
    }
    if CHECK_IN_FLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let path = ui_db_path.to_path_buf();
    if std::thread::Builder::new()
        .name("tachyon-update".into())
        .spawn(move || {
            let _guard = InFlightGuard;
            let now = Utc::now().timestamp();
            let Ok(ledger) = UiLedger::open(&path) else {
                return;
            };
            match check_latest_release() {
                Ok((latest, release_url)) => {
                    let _ =
                        ledger.record_update_check_success(now, &latest.to_string(), &release_url);
                }
                Err(_) => {
                    let _ = record_check_error(&ledger, now, mode);
                }
            }
        })
        .is_err()
    {
        CHECK_IN_FLIGHT.store(false, Ordering::Release);
    }
}

fn record_check_error(ledger: &UiLedger, now: i64, mode: UpdateCheckMode) -> Result<()> {
    let backoff_secs = match mode {
        UpdateCheckMode::Daily => DAILY_ERROR_BACKOFF_SECS,
        UpdateCheckMode::Off | UpdateCheckMode::Weekly => ERROR_BACKOFF_SECS,
    };
    ledger.record_update_check_error(now, backoff_secs)
}

/// Downloads and verifies the installer, then launches it in a detached process.
#[cfg(windows)]
pub fn install_update<F: Fn(UpdateInstallPhase)>(version: SemVer, on_phase: F) -> Result<()> {
    installer::install(version, on_phase)
}

#[cfg(not(windows))]
pub fn install_update<F: Fn(UpdateInstallPhase)>(_version: SemVer, _on_phase: F) -> Result<()> {
    Err(Error::Unsupported(
        "one-click update install is only available on Windows".to_string(),
    ))
}

fn try_begin_install(now: Instant) -> Option<u64> {
    let mut attempt = INSTALL_ATTEMPT
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    if INSTALL_IN_FLIGHT.load(Ordering::Acquire) && !attempt.retry_due(now) {
        return None;
    }
    INSTALL_IN_FLIGHT.store(true, Ordering::Release);
    attempt.number = attempt.number.wrapping_add(1);
    attempt.installing_since = None;
    Some(attempt.number)
}

pub(crate) fn install_retry_due() -> bool {
    INSTALL_ATTEMPT
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .retry_due(Instant::now())
}

fn report_install_phase(number: u64, phase: &Mutex<UpdateInstallPhase>, next: UpdateInstallPhase) {
    let mut phase = phase.lock().unwrap_or_else(|err| err.into_inner());
    let mut attempt = INSTALL_ATTEMPT
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    if attempt.number != number {
        return;
    }
    let failed = matches!(&next, UpdateInstallPhase::Error(_));
    if next == UpdateInstallPhase::Installing {
        attempt.installing_since = Some(Instant::now());
    }
    *phase = next;
    if failed {
        attempt.installing_since = None;
        INSTALL_IN_FLIGHT.store(false, Ordering::Release);
    }
}

/// Starts one installer worker and permits a retry if the Installing phase lasts over three minutes.
pub fn spawn_one_click_update(version: SemVer, phase: Arc<Mutex<UpdateInstallPhase>>) -> bool {
    let Some(number) = try_begin_install(Instant::now()) else {
        return false;
    };
    report_install_phase(number, &phase, UpdateInstallPhase::Downloading);
    let worker_phase = Arc::clone(&phase);
    if std::thread::Builder::new()
        .name("tachyon-install".into())
        .spawn(move || {
            let mut guard = InstallGuard {
                armed: true,
                attempt: number,
                phase: &worker_phase,
            };
            let report = |next| report_install_phase(number, &worker_phase, next);
            if let Err(err) = install_update(version, report) {
                report(UpdateInstallPhase::Error(err.to_string()));
            }
            guard.armed = false;
        })
        .is_err()
    {
        report_install_phase(
            number,
            &phase,
            UpdateInstallPhase::Error("Could not start update".into()),
        );
        return false;
    }
    true
}

#[cfg(windows)]
mod installer {
    use std::fs::{self, File};
    use std::io::{self, Write};
    use std::os::windows::{fs::MetadataExt, process::CommandExt};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use tachyon_core::update::{
        checksums_download_url, installer_asset_name, installer_download_url, parse_sha256sums,
        verify_sha256, Sha256, MAX_INSTALLER_BYTES, MAX_SUMS_BYTES,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    use windows_sys::Win32::System::Threading::DETACHED_PROCESS;

    use super::{winhttp, Error, Result, SemVer, UpdateInstallPhase, INSTALLER_ARGS};

    const TEMP_PREFIX: &str = "tachyon-update-";
    const STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

    struct UpdateDir {
        path: PathBuf,
        keep: bool,
    }

    impl Drop for UpdateDir {
        fn drop(&mut self) {
            if !self.keep {
                let _ = fs::remove_dir_all(&self.path);
            }
        }
    }

    fn io_error(context: &'static str) -> impl FnOnce(io::Error) -> Error {
        move |source| Error::Io { context, source }
    }

    fn sweep_stale_dirs(temp: &Path, now: SystemTime) {
        let Ok(entries) = fs::read_dir(temp) else {
            return;
        };
        for entry in entries.flatten() {
            if !entry.file_name().to_string_lossy().starts_with(TEMP_PREFIX) {
                continue;
            }
            let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if metadata.is_dir()
                && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
                && metadata.modified().is_ok_and(|modified| {
                    now.duration_since(modified)
                        .is_ok_and(|age| age > STALE_AFTER)
                })
            {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }

    pub(super) fn install(version: SemVer, on_phase: impl Fn(UpdateInstallPhase)) -> Result<()> {
        let temp = std::env::temp_dir();
        sweep_stale_dirs(&temp, SystemTime::now());
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let path = temp.join(format!("{TEMP_PREFIX}{}-{millis}", std::process::id()));
        fs::create_dir(&path).map_err(io_error("create update directory"))?;
        let mut dir = UpdateDir { path, keep: false };

        on_phase(UpdateInstallPhase::Downloading);
        let asset_name = installer_asset_name(version);
        let installer_path = dir.path.join(&asset_name);
        let mut sha256 = Sha256::new();
        {
            let mut file =
                File::create_new(&installer_path).map_err(io_error("create installer file"))?;
            winhttp::download(
                &installer_download_url(version),
                MAX_INSTALLER_BYTES,
                |chunk| {
                    file.write_all(chunk)
                        .map_err(io_error("write installer file"))?;
                    sha256.update(chunk);
                    Ok(())
                },
            )?;
        }
        let mut sums = Vec::new();
        winhttp::download(&checksums_download_url(version), MAX_SUMS_BYTES, |chunk| {
            sums.extend_from_slice(chunk);
            Ok(())
        })?;

        on_phase(UpdateInstallPhase::Verifying);
        verify_sha256(
            &parse_sha256sums(&sums),
            &asset_name,
            &sha256.finalize_hex(),
        )
        .map_err(Error::Refused)?;

        on_phase(UpdateInstallPhase::Installing);
        Command::new(&installer_path)
            .args(INSTALLER_ARGS)
            .creation_flags(DETACHED_PROCESS)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(io_error("launch update installer"))?;
        dir.keep = true;
        Ok(())
    }
}

#[cfg(windows)]
mod winhttp {
    use std::borrow::Cow;
    use std::ptr::{null, null_mut};

    use tachyon_core::exit::{Error, Result};
    use tachyon_core::update::{is_allowed_download_host, parse_release_tag_from_location, SemVer};
    use windows_sys::Win32::Networking::WinHttp::{
        WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
        WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
        WinHttpSetTimeouts, INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
        WINHTTP_DISABLE_REDIRECTS, WINHTTP_FLAG_ESCAPE_DISABLE_QUERY, WINHTTP_FLAG_SECURE,
        WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_LOCATION,
        WINHTTP_QUERY_STATUS_CODE,
    };

    const GITHUB_HOST: &str = "github.com";
    const RELEASE_PATH: &str = "/mariyaholic/tachyon/releases/latest";
    const HEAD_TIMEOUT_MS: i32 = 3_000;
    const DOWNLOAD_TIMEOUT_MS: i32 = 30_000;
    const MAX_REDIRECTS: usize = 5;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    struct HInternet(*mut core::ffi::c_void);

    impl HInternet {
        fn new(handle: *mut core::ffi::c_void, context: &'static str) -> Result<Self> {
            if handle.is_null() {
                return Err(last_win_err(context));
            }
            Ok(Self(handle))
        }
    }

    impl Drop for HInternet {
        fn drop(&mut self) {
            // SAFETY: WinHTTP returned this handle and it is still open.
            unsafe {
                WinHttpCloseHandle(self.0);
            }
        }
    }

    struct Response {
        request: HInternet,
        _connection: HInternet,
    }

    fn last_win_err(context: &'static str) -> Error {
        Error::Io {
            context,
            source: std::io::Error::last_os_error(),
        }
    }

    fn open_session(timeout_ms: i32) -> Result<HInternet> {
        let agent = wide(&format!("tachyon/{}", env!("CARGO_PKG_VERSION")));
        // SAFETY: The user agent is NUL-terminated.
        let handle = unsafe {
            WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                null(),
                null(),
                0,
            )
        };
        let session = HInternet::new(handle, "open WinHTTP session")?;
        // SAFETY: The session handle is valid.
        let ok = unsafe {
            WinHttpSetTimeouts(session.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms)
        };
        if ok == 0 {
            return Err(last_win_err("set WinHTTP timeouts"));
        }
        Ok(session)
    }

    fn send_request(session: &HInternet, verb: &str, host: &str, target: &str) -> Result<Response> {
        let host = wide(host);
        // SAFETY: The session handle is valid and the host is NUL-terminated.
        let handle =
            unsafe { WinHttpConnect(session.0, host.as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0) };
        let connection = HInternet::new(handle, "open WinHTTP connection")?;

        let verb = wide(verb);
        let target = wide(target);
        // SAFETY: The connection handle is valid. The verb and target are NUL-terminated.
        let handle = unsafe {
            WinHttpOpenRequest(
                connection.0,
                verb.as_ptr(),
                target.as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE | WINHTTP_FLAG_ESCAPE_DISABLE_QUERY,
            )
        };
        let request = HInternet::new(handle, "open WinHTTP request")?;

        let disable = WINHTTP_DISABLE_REDIRECTS;
        // SAFETY: The request handle is valid and the option buffer holds a u32.
        let ok = unsafe {
            WinHttpSetOption(
                request.0,
                WINHTTP_OPTION_DISABLE_FEATURE,
                (&disable as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            )
        };
        if ok == 0 {
            return Err(last_win_err("disable WinHTTP redirects"));
        }

        // SAFETY: The request handle is valid. The request has no extra headers or body.
        let sent = unsafe { WinHttpSendRequest(request.0, null(), 0, null_mut(), 0, 0, 0) };
        if sent == 0 {
            return Err(last_win_err("send WinHTTP request"));
        }

        // SAFETY: WinHTTP successfully sent the request.
        let received = unsafe { WinHttpReceiveResponse(request.0, null_mut()) };
        if received == 0 {
            return Err(last_win_err("receive WinHTTP response"));
        }
        Ok(Response {
            request,
            _connection: connection,
        })
    }

    impl Response {
        fn status(&self) -> Result<u32> {
            let mut status = 0u32;
            let mut byte_len = std::mem::size_of_val(&status) as u32;
            // SAFETY: The request has a response and the buffer holds a u32.
            let got = unsafe {
                WinHttpQueryHeaders(
                    self.request.0,
                    WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                    null(),
                    (&mut status as *mut u32).cast(),
                    &mut byte_len,
                    null_mut(),
                )
            };
            if got == 0 {
                return Err(last_win_err("read WinHTTP response status"));
            }
            Ok(status)
        }

        fn location(&self) -> Result<String> {
            let mut byte_len = 0u32;
            // SAFETY: The null output buffer asks WinHTTP for the required length.
            unsafe {
                WinHttpQueryHeaders(
                    self.request.0,
                    WINHTTP_QUERY_LOCATION,
                    null(),
                    null_mut(),
                    &mut byte_len,
                    null_mut(),
                );
            }
            if byte_len == 0 {
                return Err(last_win_err("read WinHTTP redirect Location header"));
            }

            let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
            // SAFETY: The buffer has at least byte_len bytes.
            let got = unsafe {
                WinHttpQueryHeaders(
                    self.request.0,
                    WINHTTP_QUERY_LOCATION,
                    null(),
                    buf.as_mut_ptr().cast(),
                    &mut byte_len,
                    null_mut(),
                )
            };
            if got == 0 {
                return Err(last_win_err("read WinHTTP redirect Location header"));
            }
            buf.truncate(byte_len as usize / 2);
            if buf.last() == Some(&0) {
                buf.pop();
            }
            String::from_utf16(&buf)
                .map_err(|_| Error::Refused("the redirect Location contains invalid text".into()))
        }

        fn stream(
            &self,
            max_bytes: usize,
            mut on_chunk: impl FnMut(&[u8]) -> Result<()>,
        ) -> Result<()> {
            let mut downloaded = 0;
            let mut buf = [0u8; 16 * 1024];
            loop {
                let mut count = 0u32;
                // SAFETY: The request has a response and WinHTTP can write up to buf.len() bytes.
                let ok = unsafe {
                    WinHttpReadData(
                        self.request.0,
                        buf.as_mut_ptr().cast(),
                        buf.len() as u32,
                        &mut count,
                    )
                };
                if ok == 0 {
                    return Err(last_win_err("read update download"));
                }
                if count == 0 {
                    return Ok(());
                }
                downloaded += count as usize;
                if downloaded > max_bytes {
                    return Err(Error::Refused(format!(
                        "update download exceeded {max_bytes} bytes"
                    )));
                }
                on_chunk(&buf[..count as usize])?;
            }
        }
    }

    pub(super) fn head_latest_release() -> Result<(SemVer, String)> {
        let session = open_session(HEAD_TIMEOUT_MS)?;
        let response = send_request(&session, "HEAD", GITHUB_HOST, RELEASE_PATH)?;
        let status = response.status()?;
        if !matches!(status, 301 | 302 | 303 | 307 | 308) {
            return Err(Error::Io {
                context: "read latest release redirect status",
                source: std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("GitHub returned HTTP {status} instead of a release redirect"),
                ),
            });
        }
        let location = response.location()?;
        parse_release_tag_from_location(&location).ok_or_else(|| Error::Io {
            context: "parse release tag from Location header",
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "GitHub did not return a Tachyon release tag",
            ),
        })
    }

    pub(super) fn download(
        url: &str,
        max_bytes: usize,
        on_chunk: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let session = open_session(DOWNLOAD_TIMEOUT_MS)?;
        let mut url = url.to_owned();
        let mut redirects = 0;
        loop {
            if !is_allowed_download_host(&url) {
                return Err(Error::Refused(
                    "update download URL is outside GitHub Releases".into(),
                ));
            }
            let (_, rest) = url.split_once("://").unwrap();
            let rest = rest.split('#').next().unwrap_or_default();
            let (authority, target) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
            let host = authority.strip_suffix(":443").unwrap_or(authority);
            let target = if target.starts_with('/') {
                Cow::Borrowed(target)
            } else {
                Cow::Owned(format!("/{target}"))
            };
            let response = send_request(&session, "GET", host, &target)?;
            match response.status()? {
                200 => return response.stream(max_bytes, on_chunk),
                301 | 302 | 303 | 307 | 308 => {
                    if redirects == MAX_REDIRECTS {
                        return Err(Error::Refused(
                            "update download exceeded five redirects".into(),
                        ));
                    }
                    let location = response.location()?;
                    url = if location.starts_with("//") {
                        format!("https:{location}")
                    } else if location.starts_with('/') {
                        format!("https://{authority}{location}")
                    } else {
                        location
                    };
                    redirects += 1;
                }
                status => {
                    return Err(Error::Refused(format!(
                        "update download returned HTTP {status}"
                    )))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static INSTALL_TESTS: Mutex<()> = Mutex::new(());

    #[test]
    fn installer_preference_tasks_run_only_interactively() {
        let run_entries: Vec<_> = include_str!("../../../installer/tachyon.iss")
            .lines()
            .skip_while(|line| *line != "[Run]")
            .skip(1)
            .take_while(|line| !line.starts_with('['))
            .collect();
        for (command, task) in [
            ("autostart enable", "autostart"),
            ("integration context-menu enable", "contextmenu"),
            ("integration default-app enable", "defaultapp"),
            ("update --set-policy daily", "dailyupdate"),
        ] {
            let parameters = format!("Parameters: \"{command}\";");
            let entry = run_entries
                .iter()
                .find(|line| line.contains(&parameters))
                .unwrap_or_else(|| panic!("missing installer task {task}"));
            assert!(entry.contains(&format!("; Tasks: {task};")), "{entry}");
            assert!(entry.contains("; Check: not WizardSilent;"), "{entry}");
        }
    }

    #[cfg(not(windows))]
    fn wait_for_worker(in_flight: &AtomicBool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while in_flight.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "update worker did not finish");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn spawn_if_due_obeys_daily_and_weekly_schedules() {
        let dir = std::env::temp_dir().join(format!("tachyon-upd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let paths = Paths::from_home(dir.clone());
        let ui_db = &paths.ui_db;
        let cfg = Config::default();
        let st = UpdateState::default();
        spawn_if_due(ui_db, &cfg, &st);
        assert!(!CHECK_IN_FLIGHT.load(Ordering::Acquire));

        let now = Utc::now().timestamp();
        let fresh_state = UpdateState {
            last_checked_at: Some(now),
            ..Default::default()
        };
        let day_old_state = UpdateState {
            last_checked_at: Some(now - tachyon_core::update::DAILY_INTERVAL_SECS),
            ..Default::default()
        };
        let weekly_cfg = Config {
            update_check: UpdateCheckMode::Weekly,
            ..Default::default()
        };
        let daily_cfg = Config {
            update_check: UpdateCheckMode::Daily,
            ..Default::default()
        };
        spawn_if_due(ui_db, &weekly_cfg, &day_old_state);
        spawn_if_due(ui_db, &daily_cfg, &fresh_state);
        assert!(!CHECK_IN_FLIGHT.load(Ordering::Acquire));

        let waiting = UpdateState {
            backoff_until: Some(now + DAILY_ERROR_BACKOFF_SECS),
            ..day_old_state.clone()
        };
        spawn_if_due(ui_db, &daily_cfg, &waiting);
        assert!(!CHECK_IN_FLIGHT.load(Ordering::Acquire));

        #[cfg(not(windows))]
        {
            spawn_if_due(ui_db, &daily_cfg, &day_old_state);
            wait_for_worker(&CHECK_IN_FLIGHT);
            let ledger = UiLedger::open(ui_db).unwrap();
            let assert_daily_backoff = || {
                let state = ledger.read_update_state().unwrap();
                let until = state.backoff_until.unwrap();
                assert!(
                    (now..=Utc::now().timestamp()).contains(&(until - DAILY_ERROR_BACKOFF_SECS))
                );
                assert!(!should_auto_check(
                    UpdateCheckMode::Daily,
                    &state,
                    until - 1,
                ));
                assert!(should_auto_check(UpdateCheckMode::Daily, &state, until));
            };
            assert_daily_backoff();

            std::fs::write(&paths.config, "update_check = \"daily\"").unwrap();
            ledger
                .record_update_check_error(now, ERROR_BACKOFF_SECS)
                .unwrap();
            assert!(matches!(
                run_manual_check(ui_db),
                Err(Error::Unsupported(_))
            ));
            assert_daily_backoff();
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(windows))]
    #[test]
    fn one_click_update_reports_unsupported_and_releases_install_slot() {
        let _test = INSTALL_TESTS.lock().unwrap();
        let version = SemVer::new(2, 0, 0);
        let phase = Arc::new(Mutex::new(UpdateInstallPhase::Idle));
        let expected = UpdateInstallPhase::Error(
            "unsupported: one-click update install is only available on Windows".into(),
        );
        assert!(matches!(
            install_update(version, |_| panic!("unsupported install reported progress")),
            Err(Error::Unsupported(_))
        ));

        let start = Instant::now();
        let first = try_begin_install(start).unwrap();
        assert!(!spawn_one_click_update(version, Arc::clone(&phase)));
        report_install_phase(first, &phase, UpdateInstallPhase::Downloading);
        assert_eq!(*phase.lock().unwrap(), UpdateInstallPhase::Downloading);
        report_install_phase(first, &phase, UpdateInstallPhase::Verifying);
        assert_eq!(*phase.lock().unwrap(), UpdateInstallPhase::Verifying);
        assert_eq!(try_begin_install(start + 2 * INSTALL_RETRY_AFTER), None);
        report_install_phase(first, &phase, UpdateInstallPhase::Installing);
        let installing_since = INSTALL_ATTEMPT.lock().unwrap().installing_since.unwrap();
        assert_eq!(
            try_begin_install(installing_since + INSTALL_RETRY_AFTER),
            None
        );
        let retry =
            try_begin_install(installing_since + INSTALL_RETRY_AFTER + Duration::from_secs(1))
                .unwrap();
        report_install_phase(
            first,
            &phase,
            UpdateInstallPhase::Error("late failure".into()),
        );
        assert_eq!(*phase.lock().unwrap(), UpdateInstallPhase::Installing);
        assert!(INSTALL_IN_FLIGHT.load(Ordering::Acquire));
        report_install_phase(
            retry,
            &phase,
            UpdateInstallPhase::Error("retry failed".into()),
        );

        for _ in 0..2 {
            assert!(spawn_one_click_update(version, Arc::clone(&phase)));
            wait_for_worker(&INSTALL_IN_FLIGHT);
            assert_eq!(*phase.lock().unwrap(), expected);
        }
    }

    #[test]
    fn worker_panics_release_only_the_current_install_attempt() {
        let _test = INSTALL_TESTS.lock().unwrap();
        let phase = Mutex::new(UpdateInstallPhase::Idle);
        let panic_worker = |attempt| {
            std::thread::scope(|scope| {
                let worker = scope.spawn(|| {
                    let _guard = InstallGuard {
                        armed: true,
                        attempt,
                        phase: &phase,
                    };
                    panic!("simulated install worker panic");
                });
                assert!(worker.join().is_err());
            });
        };

        let first = try_begin_install(Instant::now()).unwrap();
        report_install_phase(first, &phase, UpdateInstallPhase::Verifying);
        panic_worker(first);
        assert_eq!(
            *phase.lock().unwrap(),
            UpdateInstallPhase::Error("update worker panicked".into())
        );
        assert!(!INSTALL_IN_FLIGHT.load(Ordering::Acquire));

        let retry = try_begin_install(Instant::now()).unwrap();
        report_install_phase(retry, &phase, UpdateInstallPhase::Downloading);
        panic_worker(first);
        assert_eq!(*phase.lock().unwrap(), UpdateInstallPhase::Downloading);
        assert!(INSTALL_IN_FLIGHT.load(Ordering::Acquire));
        panic_worker(retry);
        assert!(!INSTALL_IN_FLIGHT.load(Ordering::Acquire));
    }

    #[test]
    fn cached_available_update_reads_ledger() {
        let ledger = UiLedger::open_memory().unwrap();
        assert!(cached_available_update(Some(&ledger)).is_none());
        ledger
            .record_update_check_success(
                100,
                "99.0.0",
                "https://github.com/mariyaholic/tachyon/releases/tag/v99.0.0",
            )
            .unwrap();
        let avail = cached_available_update(Some(&ledger)).unwrap();
        assert_eq!(avail.version, SemVer::new(99, 0, 0));
    }
}
