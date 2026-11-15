//! Global hotkey and tray registration helpers.

use tachyon_core::exit::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotkeyBinding {
    pub id: i32,
    pub label: String,
    pub modifiers: u32,
    pub vk: u32,
}

impl Default for HotkeyBinding {
    fn default() -> Self {
        Self {
            id: 1,
            label: "Alt+Space".to_string(),
            modifiers: 0x0001 | 0x4000, // MOD_ALT | MOD_NOREPEAT
            vk: 0x20,                   // VK_SPACE
        }
    }
}

pub trait HotkeyRegistrar {
    fn register(&mut self, binding: &HotkeyBinding) -> Result<()>;
    fn unregister(&mut self, id: i32);
}

#[derive(Debug, Default)]
pub struct SimulatedHotkeyRegistrar {
    pub taken_by: Option<(String, String)>,
    pub registered: Vec<i32>,
}

impl HotkeyRegistrar for SimulatedHotkeyRegistrar {
    fn register(&mut self, binding: &HotkeyBinding) -> Result<()> {
        if let Some((ref label, ref owner)) = self.taken_by {
            if label.eq_ignore_ascii_case(&binding.label) {
                return Err(Error::Unsupported(format!(
                    "hotkey {} already registered by '{owner}'",
                    binding.label
                )));
            }
        }
        self.registered.push(binding.id);
        Ok(())
    }

    fn unregister(&mut self, id: i32) {
        self.registered.retain(|&x| x != id);
    }
}

#[cfg(windows)]
pub struct WindowsHotkeyRegistrar;

#[cfg(windows)]
impl HotkeyRegistrar for WindowsHotkeyRegistrar {
    fn register(&mut self, binding: &HotkeyBinding) -> Result<()> {
        use std::ptr::null_mut;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::RegisterHotKey;

        let ok = unsafe { RegisterHotKey(null_mut(), binding.id, binding.modifiers, binding.vk) };
        if ok == 0 {
            return Err(Error::Unsupported(format!(
                "hotkey {} already registered by another application (os error {})",
                binding.label,
                std::io::Error::last_os_error()
            )));
        }
        Ok(())
    }

    fn unregister(&mut self, id: i32) {
        use std::ptr::null_mut;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey;
        unsafe {
            UnregisterHotKey(null_mut(), id);
        }
    }
}
