//! The thread that owns the global hotkey, and the single-instance plumbing.
//!
//! `RegisterHotKey` posts `WM_HOTKEY` to the registering thread, so that thread runs its own
//! message loop and forwards to the UI thread over a channel. A second `tachyon` launch signals a
//! named event instead of opening another window.

use std::ptr::{null, null_mut};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use eframe::egui;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, GetCurrentThreadId, OpenEventW, SetEvent, WaitForSingleObject,
    EVENT_MODIFY_STATE,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetMessageW, PeekMessageW, PostThreadMessageW, MSG, PM_NOREMOVE, WM_APP,
    WM_HOTKEY,
};

use tachyon_core::exit::{Error, Result};

use crate::hotkey::{conflict_notice, HotkeyBinding};
use crate::tray::{HotkeyRegistrar, WindowsHotkeyRegistrar};

use super::UiMsg;

const MUTEX_NAME: &str = "Local\\TachyonPaletteInstance";
const EVENT_NAME: &str = "Local\\TachyonPaletteShow";
const WM_REBIND: u32 = WM_APP + 1;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Holds the instance mutex for the process lifetime.
pub struct Instance(HANDLE);

// SAFETY: a kernel handle may be moved between threads.
unsafe impl Send for Instance {}

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: the handle is owned.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

/// `Ok(Some(_))` for the first instance. For a second one, signals the first to show and
/// returns `Ok(None)`.
pub fn single_instance() -> Result<Option<Instance>> {
    let name = wide(MUTEX_NAME);
    // SAFETY: `name` is NUL-terminated.
    let m = unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
    if m.is_null() {
        return Err(Error::Io {
            context: "create instance mutex",
            source: std::io::Error::last_os_error(),
        });
    }
    // SAFETY: plain thread-local read right after CreateMutexW.
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        let ev = wide(EVENT_NAME);
        // SAFETY: `ev` is NUL-terminated; the handle is closed below.
        unsafe {
            let h = OpenEventW(EVENT_MODIFY_STATE, 0, ev.as_ptr());
            if !h.is_null() {
                SetEvent(h);
                CloseHandle(h);
            }
            CloseHandle(m);
        }
        return Ok(None);
    }
    Ok(Some(Instance(m)))
}

/// Interrupts the hotkey thread's `GetMessageW` so it rebinds.
pub fn wake(thread_id: u32) {
    // SAFETY: posting a thread message with no pointers.
    unsafe {
        PostThreadMessageW(thread_id, WM_REBIND, 0, 0);
    }
}

fn foreground_explorer_folder() -> Option<String> {
    // SAFETY: no arguments.
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_null() {
        return None;
    }
    let hwnd = windows::Win32::Foundation::HWND(fg);
    if crate::shell::class_name(hwnd) != crate::scope::EXPLORER_CLASS {
        return None;
    }
    crate::shell::explorer_folder_for(fg as isize)
}

/// Spawns the hotkey thread and the second-launch listener. Returns the hotkey thread id.
pub fn spawn(
    binding: HotkeyBinding,
    tx: Sender<UiMsg>,
    rebind: Arc<Mutex<Option<HotkeyBinding>>>,
    ctx: egui::Context,
) -> u32 {
    let (id_tx, id_rx) = std::sync::mpsc::channel();
    let (tx2, ctx2) = (tx.clone(), ctx.clone());
    std::thread::Builder::new()
        .name("tachyon-hotkey".into())
        .spawn(move || {
            crate::shell::init_com();
            // SAFETY: no arguments. Force the thread's message queue to exist before reporting
            // the id, so posted messages are not lost.
            let id = unsafe {
                let mut msg: MSG = std::mem::zeroed();
                PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
                GetCurrentThreadId()
            };
            let _ = id_tx.send(id);
            let mut reg = WindowsHotkeyRegistrar;
            let mut current = binding;
            let notify = |res: Result<()>, b: &HotkeyBinding| {
                if let Err(e) = res {
                    let text = conflict_notice(&b.label, &owner_hint(&e));
                    eprintln!("tachyon: {e}");
                    let _ = tx2.send(UiMsg::HotkeyConflict(text));
                    super::ui::show_now();
                    ctx2.request_repaint();
                }
            };
            notify(reg.register(&current), &current);
            // SAFETY: standard message loop on this thread.
            unsafe {
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                    if msg.message == WM_HOTKEY {
                        let scope = foreground_explorer_folder();
                        // Queue the message first, then show the window itself: a hidden
                        // viewport may never run `update` to pick the message up.
                        let _ = tx2.send(UiMsg::Show { scope });
                        super::ui::show_now();
                        ctx2.request_repaint();
                    } else if msg.message == WM_REBIND {
                        let next = rebind.lock().unwrap_or_else(|e| e.into_inner()).take();
                        if let Some(next) = next {
                            UnregisterHotKey(null_mut(), current.id);
                            notify(reg.register(&next), &next);
                            current = next;
                        }
                    }
                }
            }
        })
        .expect("spawn hotkey thread");

    // Second launch listener.
    std::thread::Builder::new()
        .name("tachyon-show-event".into())
        .spawn(move || {
            let name = wide(EVENT_NAME);
            // SAFETY: `name` is NUL-terminated; auto-reset event, initially unsignalled.
            let ev = unsafe { CreateEventW(null(), 0, 0, name.as_ptr()) };
            if ev.is_null() {
                return;
            }
            loop {
                // SAFETY: `ev` is a valid event handle owned by this thread.
                if unsafe { WaitForSingleObject(ev, u32::MAX) } != 0 {
                    break;
                }
                let _ = tx.send(UiMsg::Show { scope: None });
                super::ui::show_now();
                ctx.request_repaint();
            }
        })
        .expect("spawn show-event thread");

    id_rx.recv().unwrap_or(0)
}

/// Windows does not report who holds a hotkey, so the notice says another application does.
fn owner_hint(_e: &Error) -> String {
    "another application".to_string()
}
