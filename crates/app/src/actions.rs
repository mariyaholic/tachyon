//! Extensible verb registry (`open`, `reveal`, `copy_path`) with target-existence checks.

use std::path::Path;

use tachyon_core::exit::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Open,
    Reveal,
    CopyPath,
}

#[derive(Debug, Clone)]
pub struct VerbSpec {
    pub id: Verb,
    pub name: &'static str,
    pub label: &'static str,
}

pub const M0_VERBS: [VerbSpec; 3] = [
    VerbSpec {
        id: Verb::Open,
        name: "open",
        label: "Open item",
    },
    VerbSpec {
        id: Verb::Reveal,
        name: "reveal",
        label: "Reveal in Explorer",
    },
    VerbSpec {
        id: Verb::CopyPath,
        name: "copy_path",
        label: "Copy full path",
    },
];

pub fn verify_target_exists(path: &Path) -> Result<()> {
    if !path.exists() {
        return Err(Error::NotFound(format!(
            "target no longer exists on disk: {}",
            path.display()
        )));
    }
    Ok(())
}

pub fn execute_verb(verb: Verb, target: &Path) -> Result<()> {
    verify_target_exists(target)?;
    match verb {
        Verb::Open => shell_open(target),
        Verb::Reveal => shell_reveal(target),
        Verb::CopyPath => Ok(()),
    }
}

#[cfg(windows)]
fn shell_open(path: &Path) -> Result<()> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let op: Vec<u16> = OsString::from("open")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let file: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let hinst = unsafe {
        ShellExecuteW(
            null_mut(),
            op.as_ptr(),
            file.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    };
    if (hinst as usize) <= 32 {
        return Err(Error::Io {
            context: "ShellExecuteW open",
            source: std::io::Error::last_os_error(),
        });
    }
    Ok(())
}

#[cfg(not(windows))]
fn shell_open(_path: &Path) -> Result<()> {
    Err(Error::Unsupported(
        "shell open is only supported on Windows".to_string(),
    ))
}

#[cfg(windows)]
fn shell_reveal(path: &Path) -> Result<()> {
    let status = std::process::Command::new("explorer.exe")
        .arg(format!("/select,{}", path.display()))
        .status()
        .map_err(|source| Error::Io {
            context: "launch explorer.exe /select",
            source,
        })?;
    if !status.success() {
        return Err(Error::Io {
            context: "explorer.exe /select exited non-zero",
            source: std::io::Error::other(format!("exit {:?}", status.code())),
        });
    }
    Ok(())
}

#[cfg(not(windows))]
fn shell_reveal(_path: &Path) -> Result<()> {
    Err(Error::Unsupported(
        "shell reveal is only supported on Windows".to_string(),
    ))
}
