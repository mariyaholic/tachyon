//! Near-zero-network, near-zero-resource update detection.
//!
//! Sends a single HTTPS `HEAD` request to `https://github.com/mariyaholic/tachyon/releases/latest`
//! with automatic redirects disabled, reads the `Location` header, and parses the release tag.
//! Body bytes transferred: 0. No background loop or timer thread runs while idle.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::Utc;
use tachyon_core::config::Config;
use tachyon_core::exit::Result;
use tachyon_core::ui_db::UiLedger;
use tachyon_core::update::{
    available_update, current_version, should_auto_check, AvailableUpdate, SemVer, UpdateState,
};

#[cfg(not(windows))]
use tachyon_core::exit::Error;

static CHECK_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

struct InFlightGuard;

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        CHECK_IN_FLIGHT.store(false, Ordering::Release);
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

/// Runs an immediate `HEAD` check (ignoring the 7-day throttle) and persists the outcome in
/// `tachyon-ui.sqlite`.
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
            let _ = ledger.record_update_check_error(now);
            Err(err)
        }
    }
}

/// Reads cached update availability from `tachyon-ui.sqlite` without touching the network.
pub fn cached_available_update(ledger: Option<&UiLedger>) -> Option<AvailableUpdate> {
    let state = ledger.and_then(|l| l.read_update_state().ok())?;
    available_update(current_version(), &state)
}

/// Spawns a single short-lived thread to perform one `HEAD` update check if the policy is
/// `Weekly`, the 7-day interval and 24-hour error backoff have elapsed, and no check is already
/// running. Exits as soon as the single request completes.
pub fn spawn_if_due(ui_db_path: &Path, cfg: &Config, cached_state: &UpdateState) {
    let now = Utc::now().timestamp();
    if !should_auto_check(cfg.update_check, cached_state, now) {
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
                    let _ = ledger.record_update_check_error(now);
                }
            }
        })
        .is_err()
    {
        CHECK_IN_FLIGHT.store(false, Ordering::Release);
    }
}

#[cfg(windows)]
mod winhttp {
    use std::ptr::{null, null_mut};

    use tachyon_core::exit::{Error, Result};
    use tachyon_core::update::{parse_release_tag_from_location, SemVer};
    use windows_sys::Win32::Networking::WinHttp::{
        WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
        WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
        INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
        WINHTTP_DISABLE_REDIRECTS, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_DISABLE_FEATURE,
        WINHTTP_QUERY_LOCATION,
    };

    const GITHUB_HOST: &str = "github.com";
    const RELEASE_PATH: &str = "/mariyaholic/tachyon/releases/latest";
    const TIMEOUT_MS: i32 = 3_000;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    struct HInternet(*mut core::ffi::c_void);

    impl Drop for HInternet {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: handle was returned by WinHTTP and is non-null.
                unsafe {
                    WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    fn last_win_err(context: &'static str) -> Error {
        Error::Io {
            context,
            source: std::io::Error::last_os_error(),
        }
    }

    pub fn head_latest_release() -> Result<(SemVer, String)> {
        let agent = wide(&format!("tachyon/{}", env!("CARGO_PKG_VERSION")));
        // SAFETY: `agent` is NUL-terminated; WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY respects system proxy.
        let session = unsafe {
            WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                null(),
                null(),
                0,
            )
        };
        if session.is_null() {
            return Err(last_win_err("open WinHTTP session"));
        }
        let session = HInternet(session);

        // SAFETY: timeouts apply to the session handle before connecting.
        unsafe {
            WinHttpSetTimeouts(session.0, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS);
        }

        let host = wide(GITHUB_HOST);
        // SAFETY: `session` is valid and `host` is NUL-terminated.
        let connect =
            unsafe { WinHttpConnect(session.0, host.as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0) };
        if connect.is_null() {
            return Err(last_win_err("connect to github.com"));
        }
        let connect = HInternet(connect);

        let verb = wide("HEAD");
        let path = wide(RELEASE_PATH);
        // SAFETY: `connect` is valid; `verb` and `path` are NUL-terminated.
        let request = unsafe {
            WinHttpOpenRequest(
                connect.0,
                verb.as_ptr(),
                path.as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE,
            )
        };
        if request.is_null() {
            return Err(last_win_err("open WinHTTP HEAD request"));
        }
        let request = HInternet(request);

        let disable: u32 = WINHTTP_DISABLE_REDIRECTS;
        // SAFETY: `disable` is a valid u32 buffer of 4 bytes.
        let ok = unsafe {
            WinHttpSetOption(
                request.0,
                WINHTTP_OPTION_DISABLE_REDIRECTS_COMPAT(),
                (&disable as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            )
        };
        if ok == 0 {
            return Err(last_win_err("disable WinHTTP redirects"));
        }

        // SAFETY: `request` is valid; no extra headers or body are sent.
        let sent = unsafe { WinHttpSendRequest(request.0, null(), 0, null_mut(), 0, 0, 0) };
        if sent == 0 {
            return Err(last_win_err("send WinHTTP HEAD request"));
        }

        // SAFETY: `request` was sent and `reserved` is null.
        let recvd = unsafe { WinHttpReceiveResponse(request.0, null_mut()) };
        if recvd == 0 {
            return Err(last_win_err("receive WinHTTP HEAD response"));
        }

        let mut byte_len: u32 = 0;
        // SAFETY: probing required buffer size with null output pointer.
        unsafe {
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_LOCATION,
                null(),
                null_mut(),
                &mut byte_len,
                null_mut(),
            );
        }
        if byte_len == 0 {
            return Err(Error::Io {
                context: "read release redirect Location header",
                source: std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "missing Location header on latest release response",
                ),
            });
        }

        let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
        // SAFETY: `buf` holds at least `byte_len` bytes.
        let got = unsafe {
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_LOCATION,
                null(),
                buf.as_mut_ptr().cast(),
                &mut byte_len,
                null_mut(),
            )
        };
        if got == 0 {
            return Err(last_win_err("query WinHTTP Location header"));
        }
        let wchar_len = (byte_len as usize) / 2;
        buf.truncate(wchar_len);
        while buf.last() == Some(&0) {
            buf.pop();
        }
        let location = String::from_utf16_lossy(&buf);
        parse_release_tag_from_location(&location).ok_or_else(|| Error::Io {
            context: "parse release tag from Location header",
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("unexpected Location header: {location}"),
            ),
        })
    }

    #[allow(non_snake_case)]
    const fn WINHTTP_OPTION_DISABLE_REDIRECTS_COMPAT() -> u32 {
        WINHTTP_OPTION_DISABLE_FEATURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tachyon_core::update::UpdateCheckMode;

    #[test]
    fn spawn_if_due_does_not_spawn_when_off_or_fresh() {
        let dir = std::env::temp_dir().join(format!("tachyon-upd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ui_db = dir.join("tachyon-ui.sqlite");
        let cfg = Config::default();
        let st = UpdateState::default();
        spawn_if_due(&ui_db, &cfg, &st);
        assert!(!CHECK_IN_FLIGHT.load(Ordering::Acquire));

        let weekly_cfg = Config {
            update_check: UpdateCheckMode::Weekly,
            ..Default::default()
        };
        let fresh_state = UpdateState {
            last_checked_at: Some(Utc::now().timestamp()),
            ..Default::default()
        };
        spawn_if_due(&ui_db, &weekly_cfg, &fresh_state);
        assert!(!CHECK_IN_FLIGHT.load(Ordering::Acquire));
        let _ = std::fs::remove_dir_all(&dir);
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
