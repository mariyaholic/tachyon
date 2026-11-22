//! The thread that owns the global hotkey, and the single-instance plumbing.
//!
//! `RegisterHotKey` posts `WM_HOTKEY` to the registering thread, so that thread runs its own
//! message loop and forwards to the UI thread over a channel. A second `tachyon` launch signals a
//! named event instead of opening another window.

use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use eframe::egui;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, GetCurrentThreadId, OpenEventW, SetEvent, WaitForSingleObject,
    EVENT_MODIFY_STATE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetForegroundWindow, GetMessageW, PeekMessageW, PostMessageW,
    PostThreadMessageW, TranslateMessage, MSG, PM_NOREMOVE, WM_APP, WM_CLOSE, WM_HOTKEY, WM_QUIT,
};

use tachyon_core::exit::{Error, Result};

use crate::hotkey::{conflict_notice, HotkeyBinding};
use crate::integration::win_hook::WinSearchHook;
use crate::integration::{take_launch_handoff, write_launch_handoff, LaunchHandoff};
use crate::tray::{HotkeyRegistrar, TrayCommand, TrayIcon, WindowsHotkeyRegistrar};

use super::{HotkeyRebind, UiMsg};

const MUTEX_NAME: &str = "Local\\TachyonPaletteInstance";
const EVENT_NAME: &str = "Local\\TachyonPaletteShow";
const WM_REBIND: u32 = WM_APP + 1;
const WM_WIN_SEARCH: u32 = WM_APP + 2;
const WM_TRAY_COMMAND: u32 = WM_APP + 3;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Owns the named show event handle created in [`single_instance`].
pub struct ShowEvent(HANDLE);

// SAFETY: a kernel handle may be moved between threads.
unsafe impl Send for ShowEvent {}

impl Drop for ShowEvent {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the handle is owned.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

/// Holds the instance mutex (and initial show event until spawned) for the process lifetime.
pub struct Instance {
    mutex: HANDLE,
    show_event: Option<ShowEvent>,
}

// SAFETY: kernel handles may be moved between threads.
unsafe impl Send for Instance {}

impl Instance {
    pub fn take_show_event(&mut self) -> Option<ShowEvent> {
        self.show_event.take()
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        self.show_event.take();
        // SAFETY: the handle is owned.
        unsafe {
            CloseHandle(self.mutex);
        }
    }
}

/// `Ok(Some(_))` for the first instance. For a second one, writes any launch handoff to
/// `home` and signals the first instance to show, then returns `Ok(None)`.
pub fn single_instance(
    home: &std::path::Path,
    handoff: &LaunchHandoff,
) -> Result<Option<Instance>> {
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
        let _ = write_launch_handoff(home, handoff);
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
    let ev_name = wide(EVENT_NAME);
    // SAFETY: `ev_name` is NUL-terminated; auto-reset event, initially unsignalled.
    let ev = unsafe { CreateEventW(null(), 0, 0, ev_name.as_ptr()) };
    if ev.is_null() {
        let err = std::io::Error::last_os_error();
        // SAFETY: `m` is a valid mutex handle owned by this branch.
        unsafe {
            CloseHandle(m);
        }
        return Err(Error::Io {
            context: "create show event",
            source: err,
        });
    }
    Ok(Some(Instance {
        mutex: m,
        show_event: Some(ShowEvent(ev)),
    }))
}

/// Interrupts the hotkey thread's `GetMessageW` so it rebinds.
pub fn wake(thread_id: u32) {
    // SAFETY: posting a thread message with no pointers.
    unsafe {
        PostThreadMessageW(thread_id, WM_REBIND, 0, 0);
    }
}

pub fn shutdown(thread_id: u32) {
    // SAFETY: this message carries no pointers.
    unsafe { PostThreadMessageW(thread_id, WM_QUIT, 0, 0) };
}

fn explorer_folder(fg: HWND) -> Option<String> {
    if fg.is_null() {
        return None;
    }
    let hwnd = windows::Win32::Foundation::HWND(fg);
    if crate::shell::class_name(hwnd) != crate::scope::EXPLORER_CLASS {
        return None;
    }
    crate::shell::explorer_folder_for(fg as isize)
}

pub struct HotkeyThread {
    pub id: u32,
    worker: Option<JoinHandle<()>>,
}

impl HotkeyThread {
    pub fn stop(&mut self) {
        if let Some(worker) = self.worker.take() {
            shutdown(self.id);
            let _ = worker.join();
        }
    }
}

impl Drop for HotkeyThread {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Spawns the hotkey and tray message loop and the second-launch listener.
pub(super) fn spawn(
    home: PathBuf,
    show_event: Option<ShowEvent>,
    binding: HotkeyBinding,
    intercept_win_search: Arc<AtomicBool>,
    tx: Sender<UiMsg>,
    rebind: Arc<Mutex<Option<HotkeyRebind>>>,
    ctx: egui::Context,
) -> HotkeyThread {
    let (id_tx, id_rx) = std::sync::mpsc::channel();
    let (tx2, ctx2) = (tx.clone(), ctx.clone());
    let worker = std::thread::Builder::new()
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
            let (tray_tx, tray_rx) = std::sync::mpsc::channel();
            let tray = TrayIcon::new(tray_tx, move || {
                // SAFETY: this message wakes the loop with no pointer arguments.
                unsafe { PostThreadMessageW(id, WM_TRAY_COMMAND, 0, 0) };
            })
            .map_err(|error| eprintln!("tachyon: failed to create tray icon: {error}"));
            let mut reg = WindowsHotkeyRegistrar;
            let mut current = binding;
            let notify = |err: Error, binding: &HotkeyBinding, rollback| {
                // Windows does not report which application holds the shortcut.
                let message = conflict_notice(&binding.label, "another application");
                eprintln!("tachyon: {err}");
                let _ = tx2.send(UiMsg::HotkeyConflict { message, rollback });
                super::ui::show_now();
                ctx2.request_repaint();
            };
            let mut registered = match reg.register(&current) {
                Ok(()) => true,
                Err(err) => {
                    notify(err, &current, None);
                    false
                }
            };
            let mut win_hook =
                sync_win_hook(None, intercept_win_search.load(Ordering::Acquire), id);
            // SAFETY: standard message loop on this thread.
            unsafe {
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                    let thread_message = msg.hwnd.is_null();
                    if thread_message && matches!(msg.message, WM_HOTKEY | WM_WIN_SEARCH) {
                        let scope = explorer_folder(GetForegroundWindow());
                        // Queue the message first, then show the window itself: a hidden
                        // viewport may never run `update` to pick the message up.
                        let _ = tx2.send(UiMsg::Show { scope, query: None });
                        super::ui::show_now();
                        ctx2.request_repaint();
                    } else if thread_message && msg.message == WM_REBIND {
                        let next = rebind.lock().unwrap_or_else(|e| e.into_inner()).take();
                        if let Some(HotkeyRebind {
                            generation,
                            binding,
                        }) = next
                        {
                            let result = if registered {
                                crate::tray::rebind_hotkey(&mut reg, &mut current, &binding)
                            } else {
                                reg.register(&binding).map(|()| {
                                    current = binding.clone();
                                    registered = true;
                                })
                            };
                            if let Err(err) = result {
                                notify(err, &binding, Some((generation, current.label.clone())));
                            }
                        }
                        win_hook = sync_win_hook(
                            win_hook,
                            intercept_win_search.load(Ordering::Acquire),
                            id,
                        );
                    } else {
                        let foreground = GetForegroundWindow();
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                        while let Ok(command) = tray_rx.try_recv() {
                            let message = match command {
                                TrayCommand::ShowOrToggle => {
                                    UiMsg::Toggle(explorer_folder(foreground))
                                }
                                TrayCommand::OpenSettings => UiMsg::OpenSettings,
                                TrayCommand::ReindexNow => UiMsg::ReindexNow,
                                TrayCommand::CheckUpdates => UiMsg::CheckUpdates,
                                TrayCommand::Quit => UiMsg::Quit,
                            };
                            if tx2.send(message).is_err() {
                                break;
                            }
                            if command == TrayCommand::Quit {
                                // Wake the native event loop even when the palette is hidden.
                                if let Some(hwnd) = super::ui::find_window() {
                                    PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0);
                                }
                            } else {
                                super::ui::show_if_not_drawable();
                            }
                            ctx2.request_repaint();
                        }
                    }
                }
            }
            drop(tray);
            drop(win_hook);
            reg.unregister(current.id);
        })
        .expect("spawn hotkey thread");

    // Second launch listener.
    std::thread::Builder::new()
        .name("tachyon-show-event".into())
        .spawn(move || {
            let Some(ev) = show_event else {
                return;
            };
            loop {
                // SAFETY: `ev.0` is a valid event handle owned by this thread.
                if unsafe { WaitForSingleObject(ev.0, u32::MAX) } != 0 {
                    break;
                }
                let handoff = take_launch_handoff(&home).unwrap_or_default();
                let _ = tx.send(UiMsg::Show {
                    scope: handoff.scope,
                    query: handoff.query,
                });
                super::ui::show_now();
                ctx.request_repaint();
            }
        })
        .expect("spawn show-event thread");

    HotkeyThread {
        id: id_rx.recv().unwrap_or(0),
        worker: Some(worker),
    }
}

fn sync_win_hook(
    current: Option<WinSearchHook>,
    want: bool,
    thread_id: u32,
) -> Option<WinSearchHook> {
    match (current, want) {
        (Some(hook), true) => Some(hook),
        (None, true) => match WinSearchHook::install(thread_id, WM_WIN_SEARCH) {
            Ok(hook) => Some(hook),
            Err(e) => {
                eprintln!("tachyon: failed to install Win+S keyboard hook: {e}");
                None
            }
        },
        (Some(hook), false) => {
            drop(hook);
            None
        }
        (None, false) => None,
    }
}
