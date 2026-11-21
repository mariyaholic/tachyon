//! Start the palette at login (F12): `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Tachyon`
//! holds `"<exe>" --background`. `--background` starts the palette hidden.

#[cfg(not(windows))]
use tachyon_core::exit::Error;
use tachyon_core::exit::Result;

pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const VALUE_NAME: &str = "Tachyon";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutostartAction {
    Enable,
    Disable,
    Status,
}

impl AutostartAction {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "enable" => Some(Self::Enable),
            "disable" => Some(Self::Disable),
            "status" => Some(Self::Status),
            _ => None,
        }
    }
}

/// The value written to the Run key.
pub fn run_command(exe: &str) -> String {
    format!("\"{exe}\" --background")
}

/// Where the Run value lives. Tests use [`MemoryStore`]; Windows uses the registry.
pub trait RunStore {
    fn get(&self) -> Result<Option<String>>;
    fn set(&mut self, value: &str) -> Result<()>;
    fn remove(&mut self) -> Result<()>;
}

#[derive(Debug, Default)]
pub struct MemoryStore(pub Option<String>);

impl RunStore for MemoryStore {
    fn get(&self) -> Result<Option<String>> {
        Ok(self.0.clone())
    }
    fn set(&mut self, value: &str) -> Result<()> {
        self.0 = Some(value.to_string());
        Ok(())
    }
    fn remove(&mut self) -> Result<()> {
        self.0 = None;
        Ok(())
    }
}

/// Applies `action` and returns the line to print.
pub fn apply<S: RunStore>(store: &mut S, action: AutostartAction, exe: &str) -> Result<String> {
    match action {
        AutostartAction::Enable => {
            store.set(&run_command(exe))?;
            Ok("autostart enabled".to_string())
        }
        AutostartAction::Disable => {
            store.remove()?;
            Ok("autostart disabled".to_string())
        }
        AutostartAction::Status => Ok(match store.get()? {
            Some(v) => format!("autostart enabled: {v}"),
            None => "autostart disabled".to_string(),
        }),
    }
}

#[cfg(windows)]
pub struct RegistryStore;

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
impl RunStore for RegistryStore {
    fn get(&self) -> Result<Option<String>> {
        use windows_sys::Win32::System::Registry::{
            RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ,
        };
        let (key, name) = (wide(RUN_KEY), wide(VALUE_NAME));
        let mut size: u32 = 0;
        // SAFETY: key/name are NUL-terminated; a null data pointer asks for the size only.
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
        if rc != 0 {
            return Ok(None);
        }
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        // SAFETY: `buf` holds `size` bytes.
        let rc = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if rc != 0 {
            return Ok(None);
        }
        while buf.last() == Some(&0) {
            buf.pop();
        }
        Ok(Some(String::from_utf16_lossy(&buf)))
    }

    fn set(&mut self, value: &str) -> Result<()> {
        use windows_sys::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
        let (key, name, data) = (wide(RUN_KEY), wide(VALUE_NAME), wide(value));
        // SAFETY: all buffers are NUL-terminated UTF-16; the byte length includes the NUL.
        let rc = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                data.as_ptr().cast(),
                (data.len() * 2) as u32,
            )
        };
        if rc != 0 {
            return Err(tachyon_core::exit::Error::Io {
                context: "write HKCU Run value",
                source: std::io::Error::from_raw_os_error(rc as i32),
            });
        }
        Ok(())
    }

    fn remove(&mut self) -> Result<()> {
        use windows_sys::Win32::System::Registry::{RegDeleteKeyValueW, HKEY_CURRENT_USER};
        let (key, name) = (wide(RUN_KEY), wide(VALUE_NAME));
        // SAFETY: key/name are NUL-terminated.
        let rc = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) };
        // ERROR_FILE_NOT_FOUND (2) means it was already gone.
        if rc != 0 && rc != 2 {
            return Err(tachyon_core::exit::Error::Io {
                context: "delete HKCU Run value",
                source: std::io::Error::from_raw_os_error(rc as i32),
            });
        }
        Ok(())
    }
}

/// Runs `action` against the real registry (Windows) or reports it is unsupported.
pub fn run_platform(action: AutostartAction) -> Result<String> {
    #[cfg(windows)]
    {
        let exe = std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "tachyon.exe".to_string());
        apply(&mut RegistryStore, action, &exe)
    }
    #[cfg(not(windows))]
    {
        let _ = action;
        Err(Error::Unsupported(
            "autostart uses the Windows registry".to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enable_status_disable_round_trip() {
        let mut s = MemoryStore::default();
        assert_eq!(
            apply(&mut s, AutostartAction::Status, "x").unwrap(),
            "autostart disabled"
        );
        apply(&mut s, AutostartAction::Enable, r"C:\Tools\tachyon.exe").unwrap();
        assert_eq!(
            s.0.as_deref(),
            Some(r#""C:\Tools\tachyon.exe" --background"#)
        );
        assert!(apply(&mut s, AutostartAction::Status, "x")
            .unwrap()
            .starts_with("autostart enabled"));
        apply(&mut s, AutostartAction::Disable, "x").unwrap();
        assert!(s.0.is_none());
    }

    #[test]
    fn action_names_parse() {
        assert_eq!(
            AutostartAction::parse("Enable"),
            Some(AutostartAction::Enable)
        );
        assert_eq!(AutostartAction::parse("nope"), None);
    }
}
