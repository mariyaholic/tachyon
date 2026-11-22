//! Default Apps registry registration for Tachyon search URIs (`search-ms:` and `tachyon:`).

use tachyon_core::exit::{Error, Result};

pub const REGISTERED_APPLICATIONS_KEY: &str = r"Software\RegisteredApplications";
pub const CAPABILITIES_KEY: &str = r"Software\Tachyon\Capabilities";
pub const URL_ASSOCIATIONS_KEY: &str = r"Software\Tachyon\Capabilities\URLAssociations";
pub const CLASSES_SEARCH_KEY: &str = r"Software\Classes\Tachyon.Search";
pub const CLASSES_COMMAND_KEY: &str = r"Software\Classes\Tachyon.Search\shell\open\command";

pub fn command_line(exe: &str) -> String {
    format!("\"{}\" --uri \"%1\"", exe)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistrySpec {
    pub key: String,
    pub value_name: Option<String>,
    pub value_data: String,
}

pub fn build_specs(exe: &str) -> Vec<RegistrySpec> {
    let cmd = command_line(exe);
    vec![
        RegistrySpec {
            key: REGISTERED_APPLICATIONS_KEY.to_string(),
            value_name: Some("Tachyon".to_string()),
            value_data: r"Software\Tachyon\Capabilities".to_string(),
        },
        RegistrySpec {
            key: CAPABILITIES_KEY.to_string(),
            value_name: Some("ApplicationName".to_string()),
            value_data: "Tachyon".to_string(),
        },
        RegistrySpec {
            key: CAPABILITIES_KEY.to_string(),
            value_name: Some("ApplicationDescription".to_string()),
            value_data: "Fast Windows filename search".to_string(),
        },
        RegistrySpec {
            key: URL_ASSOCIATIONS_KEY.to_string(),
            value_name: Some("search-ms".to_string()),
            value_data: "Tachyon.Search".to_string(),
        },
        RegistrySpec {
            key: URL_ASSOCIATIONS_KEY.to_string(),
            value_name: Some("tachyon".to_string()),
            value_data: "Tachyon.Search".to_string(),
        },
        RegistrySpec {
            key: CLASSES_SEARCH_KEY.to_string(),
            value_name: None,
            value_data: "Tachyon Search".to_string(),
        },
        RegistrySpec {
            key: CLASSES_SEARCH_KEY.to_string(),
            value_name: Some("URL Protocol".to_string()),
            value_data: "".to_string(),
        },
        RegistrySpec {
            key: CLASSES_COMMAND_KEY.to_string(),
            value_name: None,
            value_data: cmd,
        },
    ]
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
pub fn apply(exe: &str) -> Result<()> {
    use windows_sys::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};

    let specs = build_specs(exe);
    for spec in specs {
        let key_w = wide(&spec.key);
        let val_name_w = match &spec.value_name {
            Some(n) => wide(n),
            None => vec![0u16],
        };
        let val_name_ptr = if spec.value_name.is_some() {
            val_name_w.as_ptr()
        } else {
            std::ptr::null()
        };
        let data_w = wide(&spec.value_data);

        // SAFETY: All pointers are NUL-terminated UTF-16 strings, length accounts for bytes.
        let rc = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key_w.as_ptr(),
                val_name_ptr,
                REG_SZ,
                data_w.as_ptr().cast(),
                (data_w.len() * 2) as u32,
            )
        };
        if rc != 0 {
            return Err(Error::Io {
                context: "write default app registry key",
                source: std::io::Error::from_raw_os_error(rc as i32),
            });
        }
    }
    Ok(())
}

#[cfg(windows)]
pub fn remove() -> Result<()> {
    use windows_sys::Win32::System::Registry::{
        RegDeleteKeyValueW, RegDeleteTreeW, HKEY_CURRENT_USER,
    };

    // 1. Delete Tachyon from RegisteredApplications
    let reg_apps = wide(REGISTERED_APPLICATIONS_KEY);
    let val_name = wide("Tachyon");
    // SAFETY: pointers are NUL-terminated.
    let rc = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, reg_apps.as_ptr(), val_name.as_ptr()) };
    if rc != 0 && rc != 2 && rc != 3 {
        return Err(Error::Io {
            context: "delete RegisteredApplications Tachyon value",
            source: std::io::Error::from_raw_os_error(rc as i32),
        });
    }

    // 2. Delete Software\Tachyon tree
    let tachyon_tree = wide(r"Software\Tachyon");
    // SAFETY: pointer is NUL-terminated.
    let rc = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, tachyon_tree.as_ptr()) };
    if rc != 0 && rc != 2 && rc != 3 {
        return Err(Error::Io {
            context: "delete Software\\Tachyon tree",
            source: std::io::Error::from_raw_os_error(rc as i32),
        });
    }

    // 3. Delete Software\Classes\Tachyon.Search tree
    let classes_tree = wide(r"Software\Classes\Tachyon.Search");
    // SAFETY: pointer is NUL-terminated.
    let rc = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, classes_tree.as_ptr()) };
    if rc != 0 && rc != 2 && rc != 3 {
        return Err(Error::Io {
            context: "delete Software\\Classes\\Tachyon.Search tree",
            source: std::io::Error::from_raw_os_error(rc as i32),
        });
    }

    Ok(())
}

#[cfg(windows)]
pub fn is_enabled() -> Result<bool> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};

    let key = wide(REGISTERED_APPLICATIONS_KEY);
    let name = wide("Tachyon");
    let mut size: u32 = 0;
    // SAFETY: key/name are NUL-terminated, checking presence.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        )
    };
    Ok(rc == 0)
}

#[cfg(not(windows))]
pub fn apply(_exe: &str) -> Result<()> {
    Err(Error::Unsupported(
        "Default Apps registration uses the Windows registry".to_string(),
    ))
}

#[cfg(not(windows))]
pub fn remove() -> Result<()> {
    Err(Error::Unsupported(
        "Default Apps registration uses the Windows registry".to_string(),
    ))
}

#[cfg(not(windows))]
pub fn is_enabled() -> Result<bool> {
    Err(Error::Unsupported(
        "Default Apps registration uses the Windows registry".to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_command_line() {
        assert_eq!(
            command_line(r"C:\Program Files\Tachyon\tachyon.exe"),
            r#""C:\Program Files\Tachyon\tachyon.exe" --uri "%1""#
        );
    }

    #[test]
    fn test_build_specs() {
        let specs = build_specs(r"C:\Tachyon\tachyon.exe");
        assert!(!specs.is_empty());
        assert_eq!(specs[0].key, REGISTERED_APPLICATIONS_KEY);
        assert_eq!(specs[0].value_name.as_deref(), Some("Tachyon"));
        assert_eq!(specs[3].value_name.as_deref(), Some("search-ms"));
        assert_eq!(specs[3].value_data, "Tachyon.Search");
    }

    #[test]
    fn test_non_windows_unsupported() {
        #[cfg(not(windows))]
        {
            assert!(apply("exe").is_err());
            assert!(remove().is_err());
            assert!(is_enabled().is_err());
        }
    }
}
