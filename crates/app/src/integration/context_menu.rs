//! Windows Explorer context menu integration specs and operations.

use tachyon_core::exit::{Error, Result};

/// Represents a single registry entry or value to be written or removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextMenuEntry {
    pub key_path: String,
    pub value_name: Option<String>,
    pub value_data: String,
}

/// Represents the collection of context menu entries for Tachyon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextMenuSpec {
    pub entries: Vec<ContextMenuEntry>,
}

/// Formats the command line for the context menu invocation.
pub fn command_line(exe: &str) -> String {
    format!("\"{exe}\" --in \"%V\\\\\"")
}

/// Formats the icon value for the context menu.
pub fn icon_value(exe: &str) -> String {
    format!("{exe},0")
}

/// Builds the complete context menu specification for the given executable path.
pub fn build_specs(exe: &str) -> ContextMenuSpec {
    let cmd = command_line(exe);
    let icon = icon_value(exe);

    let paths = [
        r"Software\Classes\Directory\shell\TachyonSearch",
        r"Software\Classes\Directory\Background\shell\TachyonSearch",
        r"Software\Classes\Drive\shell\TachyonSearch",
    ];

    let mut entries = Vec::new();

    for base in paths {
        // Main key default value (display label)
        entries.push(ContextMenuEntry {
            key_path: base.to_string(),
            value_name: None,
            value_data: "Search with Tachyon".to_string(),
        });

        // Icon value on the main key
        entries.push(ContextMenuEntry {
            key_path: base.to_string(),
            value_name: Some("Icon".to_string()),
            value_data: icon.clone(),
        });

        // Command subkey default value
        let command_path = format!(r"{}\command", base);
        entries.push(ContextMenuEntry {
            key_path: command_path,
            value_name: None,
            value_data: cmd.clone(),
        });
    }

    ContextMenuSpec { entries }
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
pub fn apply(exe: &str) -> Result<()> {
    use std::ptr;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY_CURRENT_USER, KEY_WRITE, REG_SZ,
    };

    let spec = build_specs(exe);

    for entry in spec.entries {
        let sub_key = wide(&entry.key_path);
        let mut hkey = ptr::null_mut();

        // SAFETY: sub_key is null-terminated, hkey is a valid output pointer.
        let rc = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                sub_key.as_ptr(),
                0,
                ptr::null_mut(),
                0,
                KEY_WRITE,
                ptr::null(),
                &mut hkey,
                ptr::null_mut(),
            )
        };

        if rc != 0 {
            return Err(Error::Io {
                context: "create context menu registry key",
                source: std::io::Error::from_raw_os_error(rc as i32),
            });
        }

        let data_bytes = wide(&entry.value_data);
        let data_ptr = data_bytes.as_ptr() as *const u8;
        let data_len = (data_bytes.len() * std::mem::size_of::<u16>()) as u32;

        let name_wide = entry.value_name.as_ref().map(|n| wide(n));
        let name_ptr = match name_wide {
            Some(ref n) => n.as_ptr(),
            None => ptr::null(),
        };

        // SAFETY: hkey is open, data_ptr and name_ptr are valid and null-terminated.
        let rc = unsafe { RegSetValueExW(hkey, name_ptr, 0, REG_SZ, data_ptr, data_len) };

        unsafe {
            RegCloseKey(hkey);
        }

        if rc != 0 {
            return Err(Error::Io {
                context: "set context menu registry value",
                source: std::io::Error::from_raw_os_error(rc as i32),
            });
        }
    }

    Ok(())
}

#[cfg(windows)]
pub fn remove() -> Result<()> {
    use windows_sys::Win32::System::Registry::{RegDeleteTreeW, HKEY_CURRENT_USER};

    let paths = [
        r"Software\Classes\Directory\shell\TachyonSearch",
        r"Software\Classes\Directory\Background\shell\TachyonSearch",
        r"Software\Classes\Drive\shell\TachyonSearch",
    ];

    for path in paths {
        let sub_key = wide(path);
        // SAFETY: sub_key is a null-terminated wide string.
        let rc = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, sub_key.as_ptr()) };

        // 2 is ERROR_FILE_NOT_FOUND, 3 is ERROR_PATH_NOT_FOUND
        if rc != 0 && rc != 2 && rc != 3 {
            return Err(Error::Io {
                context: "delete context menu registry tree",
                source: std::io::Error::from_raw_os_error(rc as i32),
            });
        }
    }

    Ok(())
}

#[cfg(windows)]
pub fn is_enabled() -> Result<bool> {
    use std::ptr;
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};

    let paths = [
        r"Software\Classes\Directory\shell\TachyonSearch\command",
        r"Software\Classes\Directory\Background\shell\TachyonSearch\command",
        r"Software\Classes\Drive\shell\TachyonSearch\command",
    ];

    for path in paths {
        let sub_key = wide(path);
        // SAFETY: sub_key is null-terminated.
        let rc = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                sub_key.as_ptr(),
                ptr::null(),
                RRF_RT_REG_SZ,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };

        if rc != 0 {
            return Ok(false);
        }
    }

    Ok(true)
}

#[cfg(not(windows))]
pub fn apply(_exe: &str) -> Result<()> {
    Err(Error::Unsupported(
        "Explorer context menu uses the Windows registry".to_string(),
    ))
}

#[cfg(not(windows))]
pub fn remove() -> Result<()> {
    Err(Error::Unsupported(
        "Explorer context menu uses the Windows registry".to_string(),
    ))
}

#[cfg(not(windows))]
pub fn is_enabled() -> Result<bool> {
    Err(Error::Unsupported(
        "Explorer context menu uses the Windows registry".to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_command_line_formatting() {
        let exe = r"C:\Program Files\Tachyon\tachyon.exe";
        assert_eq!(
            command_line(exe),
            r#""C:\Program Files\Tachyon\tachyon.exe" --in "%V\\""#
        );
    }

    #[test]
    fn test_icon_value_formatting() {
        let exe = r"C:\Program Files\Tachyon\tachyon.exe";
        assert_eq!(icon_value(exe), r"C:\Program Files\Tachyon\tachyon.exe,0");
    }

    #[test]
    fn test_build_specs_paths() {
        let exe = r"tachyon.exe";
        let spec = build_specs(exe);
        assert_eq!(spec.entries.len(), 9);

        let key_paths: Vec<&str> = spec.entries.iter().map(|e| e.key_path.as_str()).collect();
        assert!(key_paths.contains(&r"Software\Classes\Directory\shell\TachyonSearch"));
        assert!(key_paths.contains(&r"Software\Classes\Directory\Background\shell\TachyonSearch"));
        assert!(key_paths.contains(&r"Software\Classes\Drive\shell\TachyonSearch"));
        assert!(key_paths.contains(&r"Software\Classes\Directory\shell\TachyonSearch\command"));
        assert!(key_paths
            .contains(&r"Software\Classes\Directory\Background\shell\TachyonSearch\command"));
        assert!(key_paths.contains(&r"Software\Classes\Drive\shell\TachyonSearch\command"));
    }

    #[test]
    fn test_unsupported_on_non_windows() {
        #[cfg(not(windows))]
        {
            assert!(apply("tachyon.exe").is_err());
            assert!(remove().is_err());
            assert!(is_enabled().is_err());
        }
    }
}
