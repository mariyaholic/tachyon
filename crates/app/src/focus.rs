//! Taking keyboard focus when the hotkey fires (F26).
//!
//! `WM_HOTKEY` lets the process take the foreground. Windows can still refuse
//! `SetForegroundWindow` when another thread owns the input queue, so the fallback attaches this
//! thread's input to the foreground window's thread, retries, and detaches again. The algorithm
//! is generic over [`FocusApi`] so the sequence is unit-tested.

pub type Hwnd = isize;

pub trait FocusApi {
    fn foreground(&self) -> Hwnd;
    fn thread_of(&self, hwnd: Hwnd) -> u32;
    fn current_thread(&self) -> u32;
    fn set_foreground(&mut self, hwnd: Hwnd) -> bool;
    fn attach(&mut self, from: u32, to: u32, attach: bool) -> bool;
}

/// Returns true when `target` ends up as the foreground window.
pub fn acquire_focus(api: &mut dyn FocusApi, target: Hwnd) -> bool {
    api.set_foreground(target);
    if api.foreground() == target {
        return true;
    }
    let fg = api.foreground();
    let (fg_thread, me) = (api.thread_of(fg), api.current_thread());
    let attached = fg_thread != 0 && fg_thread != me && api.attach(me, fg_thread, true);
    api.set_foreground(target);
    if attached {
        api.attach(me, fg_thread, false);
    }
    api.foreground() == target
}

#[cfg(windows)]
pub struct WinFocus;

#[cfg(windows)]
impl FocusApi for WinFocus {
    fn foreground(&self) -> Hwnd {
        // SAFETY: no arguments.
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() as Hwnd }
    }

    fn thread_of(&self, hwnd: Hwnd) -> u32 {
        // SAFETY: a null or stale HWND makes the call return 0.
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(
                hwnd as _,
                std::ptr::null_mut(),
            )
        }
    }

    fn current_thread(&self) -> u32 {
        // SAFETY: no arguments.
        unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
    }

    fn set_foreground(&mut self, hwnd: Hwnd) -> bool {
        // SAFETY: a stale HWND makes the call fail.
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(hwnd as _) != 0 }
    }

    fn attach(&mut self, from: u32, to: u32, attach: bool) -> bool {
        // SAFETY: thread ids come from the calls above.
        unsafe {
            windows_sys::Win32::System::Threading::AttachThreadInput(from, to, i32::from(attach))
                != 0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        fg: Hwnd,
        refuse_until_attached: bool,
        attached: bool,
        log: Vec<String>,
    }

    impl FocusApi for Fake {
        fn foreground(&self) -> Hwnd {
            self.fg
        }
        fn thread_of(&self, _h: Hwnd) -> u32 {
            7
        }
        fn current_thread(&self) -> u32 {
            1
        }
        fn set_foreground(&mut self, hwnd: Hwnd) -> bool {
            self.log.push(format!("set {hwnd}"));
            if !self.refuse_until_attached || self.attached {
                self.fg = hwnd;
                true
            } else {
                false
            }
        }
        fn attach(&mut self, _f: u32, _t: u32, attach: bool) -> bool {
            self.log.push(format!("attach {attach}"));
            self.attached = attach;
            true
        }
    }

    #[test]
    fn direct_success_never_attaches() {
        let mut f = Fake {
            fg: 5,
            refuse_until_attached: false,
            attached: false,
            log: vec![],
        };
        assert!(acquire_focus(&mut f, 9));
        assert_eq!(f.log, vec!["set 9"]);
    }

    #[test]
    fn refusal_attaches_retries_and_detaches() {
        let mut f = Fake {
            fg: 5,
            refuse_until_attached: true,
            attached: false,
            log: vec![],
        };
        assert!(acquire_focus(&mut f, 9));
        assert_eq!(f.log, vec!["set 9", "attach true", "set 9", "attach false"]);
        assert!(!f.attached);
    }
}
