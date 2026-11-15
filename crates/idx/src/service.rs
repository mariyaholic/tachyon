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
        ServiceAction::Install => {
            mgr.install(bin_path)?;
            if let Some(c) = conn {
                set_meta(c, "service_installed", "1")?;
                record_event(c, now, None, "install", bin_path)?;
            }
        }
        ServiceAction::Remove => {
            mgr.remove()?;
            if let Some(c) = conn {
                set_meta(c, "service_installed", "0")?;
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

#[cfg(windows)]
pub struct WindowsScmManager;

#[cfg(windows)]
impl ServiceManager for WindowsScmManager {
    fn install(&mut self, bin_path: &str) -> Result<()> {
        run_sc(&[
            "create",
            SERVICE_NAME,
            &format!("binPath= \"{bin_path}\""),
            "start=",
            "auto",
        ])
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
