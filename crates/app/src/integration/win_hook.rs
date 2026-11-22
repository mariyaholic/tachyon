//! Low-level keyboard hook filter for `Win+S` and `Win+F`.
//!
//! Disabled by default. When enabled, installs a `WH_KEYBOARD_LL` hook on the hotkey thread and
//! swallows `Win+S` and `Win+F` when no Ctrl, Alt, or Shift modifier is held.

use tachyon_core::exit::{Error, Result};

pub const VK_LWIN: u32 = 0x5B;
pub const VK_RWIN: u32 = 0x5C;
pub const VK_S: u32 = 0x53;
pub const VK_F: u32 = 0x46;
pub const VK_LSHIFT: u32 = 0xA0;
pub const VK_RSHIFT: u32 = 0xA1;
pub const VK_SHIFT: u32 = 0x10;
pub const VK_LCONTROL: u32 = 0xA2;
pub const VK_RCONTROL: u32 = 0xA3;
pub const VK_CONTROL: u32 = 0x11;
pub const VK_LMENU: u32 = 0xA4;
pub const VK_RMENU: u32 = 0xA5;
pub const VK_MENU: u32 = 0x12;
pub const VK_NONAME: u32 = 0xFC;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookAction {
    PassThrough,
    SwallowAndTrigger,
    Swallow,
}

/// Pure key-event state machine deciding whether to swallow `Win+S` or `Win+F`.
#[derive(Debug, Clone, Copy, Default)]
pub struct WinSearchFilter {
    lwin_down: bool,
    rwin_down: bool,
    lctrl_down: bool,
    rctrl_down: bool,
    lalt_down: bool,
    ralt_down: bool,
    lshift_down: bool,
    rshift_down: bool,
    swallowed_s: bool,
    swallowed_f: bool,
}

impl WinSearchFilter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sync_modifiers(
        &mut self,
        lwin: bool,
        rwin: bool,
        lctrl: bool,
        rctrl: bool,
        lalt: bool,
        ralt: bool,
        lshift: bool,
        rshift: bool,
    ) {
        self.lwin_down = lwin;
        self.rwin_down = rwin;
        self.lctrl_down = lctrl;
        self.rctrl_down = rctrl;
        self.lalt_down = lalt;
        self.ralt_down = ralt;
        self.lshift_down = lshift;
        self.rshift_down = rshift;
    }

    pub fn on_key(&mut self, vk: u32, is_down: bool, injected: bool) -> HookAction {
        if injected {
            return HookAction::PassThrough;
        }

        match vk {
            VK_LWIN => {
                self.lwin_down = is_down;
                HookAction::PassThrough
            }
            VK_RWIN => {
                self.rwin_down = is_down;
                HookAction::PassThrough
            }
            VK_LCONTROL => {
                self.lctrl_down = is_down;
                HookAction::PassThrough
            }
            VK_RCONTROL => {
                self.rctrl_down = is_down;
                HookAction::PassThrough
            }
            VK_CONTROL => {
                self.lctrl_down = is_down;
                self.rctrl_down = is_down;
                HookAction::PassThrough
            }
            VK_LMENU => {
                self.lalt_down = is_down;
                HookAction::PassThrough
            }
            VK_RMENU => {
                self.ralt_down = is_down;
                HookAction::PassThrough
            }
            VK_MENU => {
                self.lalt_down = is_down;
                self.ralt_down = is_down;
                HookAction::PassThrough
            }
            VK_LSHIFT => {
                self.lshift_down = is_down;
                HookAction::PassThrough
            }
            VK_RSHIFT => {
                self.rshift_down = is_down;
                HookAction::PassThrough
            }
            VK_SHIFT => {
                self.lshift_down = is_down;
                self.rshift_down = is_down;
                HookAction::PassThrough
            }
            VK_S => self.handle_target(is_down, true),
            VK_F => self.handle_target(is_down, false),
            _ => HookAction::PassThrough,
        }
    }

    fn handle_target(&mut self, is_down: bool, is_s: bool) -> HookAction {
        let swallowed = if is_s {
            &mut self.swallowed_s
        } else {
            &mut self.swallowed_f
        };
        if is_down {
            let win_down = self.lwin_down || self.rwin_down;
            let ctrl_down = self.lctrl_down || self.rctrl_down;
            let alt_down = self.lalt_down || self.ralt_down;
            let shift_down = self.lshift_down || self.rshift_down;

            if win_down && !ctrl_down && !alt_down && !shift_down {
                if *swallowed {
                    HookAction::Swallow
                } else {
                    *swallowed = true;
                    HookAction::SwallowAndTrigger
                }
            } else {
                *swallowed = false;
                HookAction::PassThrough
            }
        } else if *swallowed {
            *swallowed = false;
            HookAction::Swallow
        } else {
            HookAction::PassThrough
        }
    }
}

pub fn is_supported() -> bool {
    cfg!(windows)
}

#[cfg(windows)]
static TARGET_TID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
#[cfg(windows)]
static TRIGGER_MSG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[cfg(windows)]
pub struct WinSearchHook {
    hook: windows_sys::Win32::UI::WindowsAndMessaging::HHOOK,
}

#[cfg(windows)]
thread_local! {
    static FILTER: std::cell::RefCell<WinSearchFilter> =
        std::cell::RefCell::new(WinSearchFilter::new());
}

#[cfg(windows)]
unsafe extern "system" fn low_level_keyboard_proc(
    code: i32,
    w_param: usize,
    l_param: isize,
) -> isize {
    use std::sync::atomic::Ordering;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, SendInput, INPUT, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, PostThreadMessageW, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_INJECTED, WM_KEYDOWN,
        WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
    };

    if code == HC_ACTION as i32 {
        // SAFETY: Windows passes a valid KBDLLHOOKSTRUCT pointer when code == HC_ACTION.
        let kb = unsafe { *(l_param as *const KBDLLHOOKSTRUCT) };
        let vk = kb.vkCode;
        let injected = (kb.flags & LLKHF_INJECTED) != 0;
        let is_down = w_param == WM_KEYDOWN as usize || w_param == WM_SYSKEYDOWN as usize;
        let is_up = w_param == WM_KEYUP as usize || w_param == WM_SYSKEYUP as usize;

        if is_down || is_up {
            let action = if !injected && is_down && (vk == VK_S || vk == VK_F) {
                let async_down = |key: u32| -> bool {
                    // SAFETY: GetAsyncKeyState takes a virtual-key code and returns a bitmask.
                    unsafe { (GetAsyncKeyState(key as i32) & (0x8000u16 as i16)) != 0 }
                };
                let lwin = async_down(VK_LWIN);
                let rwin = async_down(VK_RWIN);
                let lctrl = async_down(VK_LCONTROL);
                let rctrl = async_down(VK_RCONTROL);
                let lalt = async_down(VK_LMENU);
                let ralt = async_down(VK_RMENU);
                let lshift = async_down(VK_LSHIFT);
                let rshift = async_down(VK_RSHIFT);
                FILTER.with(|f| {
                    let mut filter = f.borrow_mut();
                    filter.sync_modifiers(lwin, rwin, lctrl, rctrl, lalt, ralt, lshift, rshift);
                    filter.on_key(vk, is_down, injected)
                })
            } else {
                FILTER.with(|f| f.borrow_mut().on_key(vk, is_down, injected))
            };

            match action {
                HookAction::SwallowAndTrigger => {
                    let tid = TARGET_TID.load(Ordering::Acquire);
                    let msg = TRIGGER_MSG.load(Ordering::Acquire);
                    if tid != 0 && msg != 0 {
                        // SAFETY: tid and msg are plain integers posted to the hotkey thread.
                        unsafe {
                            PostThreadMessageW(tid, msg, 0, 0);
                        }
                    }

                    // Inject a dummy VK_NONAME keyup so releasing Win does not open Start.
                    // SAFETY: zeroed INPUT array filled with valid keyboard event fields.
                    unsafe {
                        let mut input: INPUT = std::mem::zeroed();
                        input.r#type = INPUT_KEYBOARD;
                        input.Anonymous.ki = KEYBDINPUT {
                            wVk: VK_NONAME as u16,
                            wScan: 0,
                            dwFlags: KEYEVENTF_KEYUP,
                            time: 0,
                            dwExtraInfo: 0,
                        };
                        SendInput(1, &mut input, std::mem::size_of::<INPUT>() as i32);
                    }

                    return 1;
                }
                HookAction::Swallow => {
                    return 1;
                }
                HookAction::PassThrough => {}
            }
        }
    }

    // SAFETY: pass unhandled events to the next hook in the chain.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, w_param, l_param) }
}

#[cfg(windows)]
impl WinSearchHook {
    pub fn install(hotkey_thread_id: u32, trigger_msg: u32) -> Result<Self> {
        use std::sync::atomic::Ordering;
        use windows_sys::Win32::UI::WindowsAndMessaging::{SetWindowsHookExW, WH_KEYBOARD_LL};

        FILTER.with(|f| f.borrow_mut().reset());
        TARGET_TID.store(hotkey_thread_id, Ordering::Release);
        TRIGGER_MSG.store(trigger_msg, Ordering::Release);

        // SAFETY: low_level_keyboard_proc has system ABI; hmod is null for WH_KEYBOARD_LL.
        let hook = unsafe {
            SetWindowsHookExW(
                WH_KEYBOARD_LL,
                Some(low_level_keyboard_proc),
                std::ptr::null_mut(),
                0,
            )
        };

        if hook.is_null() {
            TARGET_TID.store(0, Ordering::Release);
            TRIGGER_MSG.store(0, Ordering::Release);
            return Err(Error::Io {
                context: "install low-level keyboard hook",
                source: std::io::Error::last_os_error(),
            });
        }

        Ok(Self { hook })
    }
}

#[cfg(windows)]
impl Drop for WinSearchHook {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        TARGET_TID.store(0, Ordering::Release);
        TRIGGER_MSG.store(0, Ordering::Release);
        FILTER.with(|f| f.borrow_mut().reset());
        // SAFETY: hook was returned by SetWindowsHookExW and is owned by this instance.
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::UnhookWindowsHookEx(self.hook);
        }
    }
}

#[cfg(not(windows))]
pub struct WinSearchHook;

#[cfg(not(windows))]
impl WinSearchHook {
    pub fn install(_hotkey_thread_id: u32, _trigger_msg: u32) -> Result<Self> {
        Err(Error::Unsupported(
            "Win+S keyboard hook requires Windows".to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win_s_intercepted() {
        let mut filter = WinSearchFilter::new();
        assert_eq!(filter.on_key(VK_LWIN, true, false), HookAction::PassThrough);
        assert_eq!(
            filter.on_key(VK_S, true, false),
            HookAction::SwallowAndTrigger
        );
        assert_eq!(filter.on_key(VK_S, false, false), HookAction::Swallow);
        assert_eq!(
            filter.on_key(VK_LWIN, false, false),
            HookAction::PassThrough
        );
    }

    #[test]
    fn rwin_f_intercepted() {
        let mut filter = WinSearchFilter::new();
        assert_eq!(filter.on_key(VK_RWIN, true, false), HookAction::PassThrough);
        assert_eq!(
            filter.on_key(VK_F, true, false),
            HookAction::SwallowAndTrigger
        );
        assert_eq!(filter.on_key(VK_F, false, false), HookAction::Swallow);
        assert_eq!(
            filter.on_key(VK_RWIN, false, false),
            HookAction::PassThrough
        );
    }

    #[test]
    fn key_up_after_win_release_still_swallows() {
        let mut filter = WinSearchFilter::new();
        assert_eq!(filter.on_key(VK_LWIN, true, false), HookAction::PassThrough);
        assert_eq!(
            filter.on_key(VK_S, true, false),
            HookAction::SwallowAndTrigger
        );
        assert_eq!(
            filter.on_key(VK_LWIN, false, false),
            HookAction::PassThrough
        );
        assert_eq!(filter.on_key(VK_S, false, false), HookAction::Swallow);
    }

    #[test]
    fn win_shift_s_ignored() {
        let mut filter = WinSearchFilter::new();
        assert_eq!(filter.on_key(VK_LWIN, true, false), HookAction::PassThrough);
        assert_eq!(
            filter.on_key(VK_SHIFT, true, false),
            HookAction::PassThrough
        );
        assert_eq!(filter.on_key(VK_S, true, false), HookAction::PassThrough);
    }

    #[test]
    fn plain_s_and_f_ignored() {
        let mut filter = WinSearchFilter::new();
        assert_eq!(filter.on_key(VK_S, true, false), HookAction::PassThrough);
        assert_eq!(filter.on_key(VK_S, false, false), HookAction::PassThrough);
        assert_eq!(filter.on_key(VK_F, true, false), HookAction::PassThrough);
        assert_eq!(filter.on_key(VK_F, false, false), HookAction::PassThrough);
    }

    #[test]
    fn ctrl_win_f_and_alt_win_s_ignored() {
        let mut filter = WinSearchFilter::new();
        assert_eq!(
            filter.on_key(VK_CONTROL, true, false),
            HookAction::PassThrough
        );
        assert_eq!(filter.on_key(VK_LWIN, true, false), HookAction::PassThrough);
        assert_eq!(filter.on_key(VK_F, true, false), HookAction::PassThrough);
        filter.reset();
        assert_eq!(filter.on_key(VK_MENU, true, false), HookAction::PassThrough);
        assert_eq!(filter.on_key(VK_LWIN, true, false), HookAction::PassThrough);
        assert_eq!(filter.on_key(VK_S, true, false), HookAction::PassThrough);
    }

    #[test]
    fn injected_ignored() {
        let mut filter = WinSearchFilter::new();
        assert_eq!(filter.on_key(VK_LWIN, true, true), HookAction::PassThrough);
        assert_eq!(filter.on_key(VK_S, true, true), HookAction::PassThrough);
    }

    #[test]
    fn reset_clears_stuck_keys() {
        let mut filter = WinSearchFilter::new();
        assert_eq!(filter.on_key(VK_LWIN, true, false), HookAction::PassThrough);
        assert_eq!(
            filter.on_key(VK_S, true, false),
            HookAction::SwallowAndTrigger
        );
        filter.reset();
        assert_eq!(filter.on_key(VK_S, false, false), HookAction::PassThrough);
        assert_eq!(filter.on_key(VK_S, true, false), HookAction::PassThrough);
    }

    #[test]
    fn key_repeat_swallows_without_retriggering() {
        let mut filter = WinSearchFilter::new();
        assert_eq!(filter.on_key(VK_LWIN, true, false), HookAction::PassThrough);
        assert_eq!(
            filter.on_key(VK_S, true, false),
            HookAction::SwallowAndTrigger
        );
        assert_eq!(filter.on_key(VK_S, true, false), HookAction::Swallow);
        assert_eq!(filter.on_key(VK_S, true, false), HookAction::Swallow);
        assert_eq!(filter.on_key(VK_S, false, false), HookAction::Swallow);
        // Re-pressing S while Win is still held triggers again.
        assert_eq!(
            filter.on_key(VK_S, true, false),
            HookAction::SwallowAndTrigger
        );
        // If Win is released (or synced false) before S keyup, plain S passes through and clears swallowed.
        filter.sync_modifiers(false, false, false, false, false, false, false, false);
        assert_eq!(filter.on_key(VK_S, true, false), HookAction::PassThrough);
        assert_eq!(filter.on_key(VK_S, false, false), HookAction::PassThrough);
    }

    #[test]
    fn sync_modifiers_clears_stuck_win_after_lock_or_uac() {
        let mut filter = WinSearchFilter::new();
        assert_eq!(filter.on_key(VK_LWIN, true, false), HookAction::PassThrough);
        // Win+L / UAC steals Win keyup; sync_modifiers reports Win is actually up.
        filter.sync_modifiers(false, false, false, false, false, false, false, false);
        assert_eq!(filter.on_key(VK_S, true, false), HookAction::PassThrough);
        assert_eq!(filter.on_key(VK_S, false, false), HookAction::PassThrough);
    }
}
