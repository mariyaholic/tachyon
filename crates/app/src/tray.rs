//! Global hotkey and tray registration helpers.

use tachyon_core::exit::{Error, Result};

pub use crate::hotkey::HotkeyBinding;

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

/// Switches from `current` to `next`, restoring `current` if registering `next` fails.
pub fn rebind_hotkey(
    reg: &mut impl HotkeyRegistrar,
    current: &mut HotkeyBinding,
    next: &HotkeyBinding,
) -> Result<()> {
    reg.unregister(current.id);
    if let Err(err) = reg.register(next) {
        let _ = reg.register(current);
        return Err(err);
    }
    *current = next.clone();
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hotkey::parse;

    #[test]
    fn failed_rebind_restores_previous_hotkey() {
        let mut reg = SimulatedHotkeyRegistrar {
            taken_by: Some(("Ctrl+Shift+K".into(), "OtherApp".into())),
            registered: Vec::new(),
        };
        let mut current = parse("Ctrl+Alt+Space").unwrap();
        reg.register(&current).unwrap();
        let next = parse("Ctrl+Shift+K").unwrap();
        assert!(rebind_hotkey(&mut reg, &mut current, &next).is_err());
        assert_eq!(current.label, "Ctrl+Alt+Space");
        assert_eq!(reg.registered, vec![current.id]);
    }
}
