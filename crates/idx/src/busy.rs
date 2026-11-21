//! Retry of write transactions that lose the SQLite write lock.
//!
//! The pump, the size pass and the walk fallbacks write to `sugu.sqlite` over separate
//! connections. SQLite allows one writer at a time and `busy_timeout` bounds each wait, so a long
//! transaction on one side can make the other return `Busy`. Every statement group passed here
//! is one transaction (it rolls back as a whole when it fails), so running it again is safe.

use std::time::{Duration, Instant};

use tachyon_core::exit::{Error, Result};

/// Total time spent retrying one operation before the `Busy` error is returned.
pub const RETRY_WINDOW: Duration = Duration::from_secs(60);
const FIRST_PAUSE: Duration = Duration::from_millis(10);
const MAX_PAUSE: Duration = Duration::from_millis(250);

/// Runs `f`, repeating it while it fails with `Busy`, until it succeeds, fails otherwise,
/// `stop()` is true or [`RETRY_WINDOW`] has passed.
pub fn retry_busy<T>(stop: &dyn Fn() -> bool, f: impl FnMut() -> Result<T>) -> Result<T> {
    retry_busy_for(RETRY_WINDOW, stop, f)
}

pub fn retry_busy_for<T>(
    window: Duration,
    stop: &dyn Fn() -> bool,
    mut f: impl FnMut() -> Result<T>,
) -> Result<T> {
    let started = Instant::now();
    let mut pause = FIRST_PAUSE;
    loop {
        match f() {
            Err(Error::Busy(_)) if !stop() && started.elapsed() < window => {
                std::thread::sleep(pause);
                pause = (pause * 2).min(MAX_PAUSE);
            }
            other => return other,
        }
    }
}

/// Test helper: holds the write lock of `db` for `hold`, `rounds` times with short gaps, from
/// another thread. Returns once the first hold has begun.
#[cfg(test)]
pub(crate) fn lock_holder(
    db: std::path::PathBuf,
    rounds: usize,
    hold: Duration,
) -> std::thread::JoinHandle<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    let h = std::thread::spawn(move || {
        let c = tachyon_core::db::open_writer(&db, 2000).unwrap();
        for i in 0..rounds {
            c.execute_batch("BEGIN IMMEDIATE").unwrap();
            if i == 0 {
                tx.send(()).unwrap();
            }
            std::thread::sleep(hold);
            c.execute_batch("COMMIT").unwrap();
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    rx.recv().unwrap();
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_busy_then_succeeds() {
        let mut n = 0;
        let got = retry_busy(&|| false, || {
            n += 1;
            if n < 3 {
                Err(Error::Busy("locked".into()))
            } else {
                Ok(n)
            }
        });
        assert_eq!(got.unwrap(), 3);
    }

    #[test]
    fn other_errors_and_stop_return_at_once() {
        let mut n = 0;
        let got: Result<()> = retry_busy(&|| false, || {
            n += 1;
            Err(Error::Refused("no".into()))
        });
        assert!(matches!(got, Err(Error::Refused(_))));
        assert_eq!(n, 1);
        let got: Result<()> = retry_busy(&|| true, || Err(Error::Busy("x".into())));
        assert!(matches!(got, Err(Error::Busy(_))));
    }

    #[test]
    fn gives_up_after_the_window() {
        let got: Result<()> = retry_busy_for(Duration::from_millis(30), &|| false, || {
            Err(Error::Busy("x".into()))
        });
        assert!(matches!(got, Err(Error::Busy(_))));
    }
}
