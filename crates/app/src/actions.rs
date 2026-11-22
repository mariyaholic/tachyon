//! Verb registry for palette results (F04, F08, F29) with target-existence checks.
//!
//! | Verb | Key | Effect |
//! |---|---|---|
//! | `Open` | Enter | `ShellExecuteW` verb `open` |
//! | `Reveal` | Ctrl+Enter | Explorer with the item selected |
//! | `CopyPath` | Ctrl+C | path as `CF_UNICODETEXT` |
//! | `CopyFile` | Ctrl+Shift+C | the file itself as `CF_HDROP` |
//! | `RunAsAdmin` | Shift+Enter | `ShellExecuteW` verb `runas` |
//! | `OpenWith` | Ctrl+O | handler list from `SHAssocEnumHandlers`, `SHOpenWithDialog` fallback |
//!
//! Byte layouts for the clipboard formats are plain functions with unit tests. The Win32 calls
//! sit behind `#[cfg(windows)]`.

use std::path::Path;

use tachyon_core::exit::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Open,
    Reveal,
    CopyPath,
    CopyFile,
    RunAsAdmin,
    OpenWith,
}

#[derive(Debug, Clone)]
pub struct VerbSpec {
    pub id: Verb,
    pub name: &'static str,
    pub label: &'static str,
}

pub const VERBS: [VerbSpec; 6] = [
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
    VerbSpec {
        id: Verb::CopyFile,
        name: "copy_file",
        label: "Copy file",
    },
    VerbSpec {
        id: Verb::RunAsAdmin,
        name: "run_as_admin",
        label: "Run as administrator",
    },
    VerbSpec {
        id: Verb::OpenWith,
        name: "open_with",
        label: "Open with...",
    },
];

/// A handler offered by the Open with submenu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenWithHandler {
    pub name: String,
    pub ui_name: String,
}

/// Handlers recommended for the file's extension (`SHAssocEnumHandlers`).
#[cfg(windows)]
pub fn list_open_with(path: &Path) -> Result<Vec<OpenWithHandler>> {
    verify_target_exists(path)?;
    crate::shell::list_open_with(path)
}

#[cfg(not(windows))]
pub fn list_open_with(_path: &Path) -> Result<Vec<OpenWithHandler>> {
    Err(Error::Unsupported(
        "open with is only supported on Windows".to_string(),
    ))
}

/// Opens `path` with the handler whose UI name is `ui_name` (`IAssocHandler::Invoke`).
#[cfg(windows)]
pub fn invoke_open_with(path: &Path, ui_name: &str) -> Result<()> {
    verify_target_exists(path)?;
    crate::shell::invoke_open_with(path, ui_name)
}

#[cfg(not(windows))]
pub fn invoke_open_with(_path: &Path, _ui_name: &str) -> Result<()> {
    Err(Error::Unsupported(
        "open with is only supported on Windows".to_string(),
    ))
}

pub fn verb_by_name(name: &str) -> Option<Verb> {
    VERBS
        .iter()
        .find(|v| v.name.eq_ignore_ascii_case(name))
        .map(|v| v.id)
}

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
    if verb != Verb::CopyPath {
        verify_target_exists(target)?;
    }
    match verb {
        Verb::Open => shell_execute("open", target),
        Verb::RunAsAdmin => shell_execute("runas", target),
        Verb::Reveal => shell_reveal(target),
        Verb::CopyPath => copy_path(target),
        Verb::CopyFile => copy_file(target),
        Verb::OpenWith => open_with_dialog(target),
    }
}

/// `CF_UNICODETEXT` payload: UTF-16 little endian with a terminating NUL.
pub fn unicode_text_bytes(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain(std::iter::once(0))
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// `CF_HDROP` payload: a `DROPFILES` header (20 bytes: file-list offset, `POINT`, `fNC`, `fWide`)
/// followed by NUL-separated UTF-16 paths and a closing double NUL.
pub fn build_dropfiles(paths: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&20u32.to_le_bytes()); // pFiles
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.x
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.y
    out.extend_from_slice(&0u32.to_le_bytes()); // fNC
    out.extend_from_slice(&1u32.to_le_bytes()); // fWide
    for p in paths {
        for u in p.encode_utf16() {
            out.extend_from_slice(&u.to_le_bytes());
        }
        out.extend_from_slice(&0u16.to_le_bytes());
    }
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn copy_path(path: &Path) -> Result<()> {
    clipboard_set(CF_UNICODETEXT, &unicode_text_bytes(&path.to_string_lossy()))
}

fn copy_file(path: &Path) -> Result<()> {
    clipboard_set(CF_HDROP, &build_dropfiles(&[&path.to_string_lossy()]))
}

pub const CF_UNICODETEXT: u32 = 13;
pub const CF_HDROP: u32 = 15;

#[cfg(windows)]
fn clipboard_set(format: u32, bytes: &[u8]) -> Result<()> {
    use std::ptr::{copy_nonoverlapping, null_mut};
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock};

    const GMEM_MOVEABLE: u32 = 0x0002;
    let err = |context: &'static str| Error::Io {
        context,
        source: std::io::Error::last_os_error(),
    };
    // SAFETY: standard clipboard sequence. The block is owned by the clipboard after a
    // successful SetClipboardData and freed by us only when that call fails.
    unsafe {
        if OpenClipboard(null_mut()) == 0 {
            return Err(err("open clipboard"));
        }
        let result = (|| {
            if EmptyClipboard() == 0 {
                return Err(err("empty clipboard"));
            }
            let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            if mem.is_null() {
                return Err(err("allocate clipboard memory"));
            }
            let dst = GlobalLock(mem);
            if dst.is_null() {
                GlobalFree(mem);
                return Err(err("lock clipboard memory"));
            }
            copy_nonoverlapping(bytes.as_ptr(), dst.cast::<u8>(), bytes.len());
            GlobalUnlock(mem);
            if SetClipboardData(format, mem).is_null() {
                GlobalFree(mem);
                return Err(err("set clipboard data"));
            }
            Ok(())
        })();
        CloseClipboard();
        result
    }
}

#[cfg(not(windows))]
fn clipboard_set(_format: u32, _bytes: &[u8]) -> Result<()> {
    Err(Error::Unsupported(
        "clipboard access is only supported on Windows".to_string(),
    ))
}

#[cfg(windows)]
fn shell_execute(verb: &str, path: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let op: Vec<u16> = verb.encode_utf16().chain(std::iter::once(0)).collect();
    let file: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: both strings are NUL-terminated and outlive the call.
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
            context: if verb == "runas" {
                "ShellExecuteW runas"
            } else {
                "ShellExecuteW open"
            },
            source: std::io::Error::last_os_error(),
        });
    }
    Ok(())
}

#[cfg(not(windows))]
fn shell_execute(_verb: &str, _path: &Path) -> Result<()> {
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
    // explorer.exe exits 1 even when it succeeds; only a failure to start is an error.
    let _ = status;
    Ok(())
}

#[cfg(not(windows))]
fn shell_reveal(_path: &Path) -> Result<()> {
    Err(Error::Unsupported(
        "shell reveal is only supported on Windows".to_string(),
    ))
}

#[cfg(windows)]
fn open_with_dialog(path: &Path) -> Result<()> {
    crate::shell::open_with_dialog(path)
}

#[cfg(not(windows))]
fn open_with_dialog(_path: &Path) -> Result<()> {
    Err(Error::Unsupported(
        "open with is only supported on Windows".to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verb_table_covers_every_verb_once() {
        let mut names: Vec<_> = VERBS.iter().map(|v| v.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), 6);
        assert_eq!(verb_by_name("Run_As_Admin"), Some(Verb::RunAsAdmin));
        assert_eq!(verb_by_name("nope"), None);
    }

    #[test]
    fn unicode_text_is_nul_terminated_utf16() {
        assert_eq!(unicode_text_bytes("A\u{e9}"), vec![0x41, 0, 0xe9, 0, 0, 0]);
        assert_eq!(unicode_text_bytes(""), vec![0, 0]);
    }

    #[test]
    fn dropfiles_layout() {
        let b = build_dropfiles(&[r"C:\a.txt", r"C:\b c.txt"]);
        assert_eq!(u32::from_le_bytes(b[0..4].try_into().unwrap()), 20);
        assert_eq!(
            u32::from_le_bytes(b[16..20].try_into().unwrap()),
            1,
            "fWide"
        );
        let units: Vec<u16> = b[20..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        let expect: Vec<u16> = r"C:\a.txt"
            .encode_utf16()
            .chain([0])
            .chain(r"C:\b c.txt".encode_utf16())
            .chain([0, 0])
            .collect();
        assert_eq!(units, expect);
    }

    #[test]
    fn dropfiles_with_no_paths_is_header_and_double_nul() {
        assert_eq!(build_dropfiles(&[]).len(), 22);
    }

    #[test]
    fn missing_target_is_not_found_except_for_copy_path() {
        let p = Path::new("/definitely/not/here/zz");
        for v in [
            Verb::Open,
            Verb::Reveal,
            Verb::CopyFile,
            Verb::RunAsAdmin,
            Verb::OpenWith,
        ] {
            let e = execute_verb(v, p).unwrap_err();
            assert_eq!(e.exit(), tachyon_core::exit::Exit::NotFound);
        }
        // CopyPath skips the existence check and fails only for lack of a clipboard.
        #[cfg(not(windows))]
        assert_eq!(
            execute_verb(Verb::CopyPath, p).unwrap_err().exit(),
            tachyon_core::exit::Exit::Unsupported
        );
    }
}
