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

/// Registers the new shortcut before releasing the current one.
pub fn rebind_hotkey(
    reg: &mut impl HotkeyRegistrar,
    current: &mut HotkeyBinding,
    next: &HotkeyBinding,
) -> Result<()> {
    if (current.modifiers, current.vk) == (next.modifiers, next.vk) {
        return Ok(());
    }
    let mut next = next.clone();
    // Use a different Win32 registration ID so either shortcut can be unregistered on its own.
    next.id = if current.id == 1 { 2 } else { 1 };
    reg.register(&next)?;
    reg.unregister(current.id);
    *current = next;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    ShowOrToggle,
    OpenSettings,
    ReindexNow,
    CheckUpdates,
    Quit,
}

#[cfg(windows)]
pub use native::{apply_window_icon, TrayIcon};

#[cfg(windows)]
mod native {
    use super::TrayCommand;
    use std::cell::Cell;
    use std::io;
    use std::mem::{size_of, zeroed};
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::ptr::{null, null_mut};
    use std::rc::Rc;
    use std::sync::{mpsc::Sender, OnceLock};
    use windows_sys::w;
    use windows_sys::Win32::Foundation::{
        ERROR_CLASS_ALREADY_EXISTS, HMODULE, HWND, LPARAM, LRESULT, POINT, WPARAM,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_SETVERSION,
        NOTIFYICONDATAW, NOTIFYICON_VERSION,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CopyIcon, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
        DestroyMenu, DestroyWindow, GetCursorPos, GetWindowLongPtrW, LoadIconW, LoadImageW,
        PostMessageW, RegisterClassW, RegisterWindowMessageW, SendMessageW, SetForegroundWindow,
        SetWindowLongPtrW, TrackPopupMenu, CREATESTRUCTW, GWLP_USERDATA, HICON, ICON_BIG,
        ICON_SMALL, IDI_APPLICATION, IMAGE_ICON, MF_SEPARATOR, MF_STRING, TPM_RIGHTBUTTON, WM_APP,
        WM_COMMAND, WM_CONTEXTMENU, WM_LBUTTONUP, WM_NCCREATE, WM_NCDESTROY, WM_NULL, WM_RBUTTONUP,
        WM_SETICON, WNDCLASSW, WS_POPUP,
    };

    const WINDOW_CLASS: *const u16 = w!("TachyonTrayWindow");
    const TRAY_MESSAGE: u32 = WM_APP + 1;
    const TRAY_ID: u32 = 1;
    const ICON_RESOURCE: *const u16 = std::ptr::without_provenance(1);
    const MENU_ITEMS: [Option<(TrayCommand, *const u16)>; 6] = [
        Some((TrayCommand::ShowOrToggle, w!("Open Tachyon"))),
        Some((TrayCommand::OpenSettings, w!("Settings..."))),
        Some((TrayCommand::ReindexNow, w!("Re-index now"))),
        Some((TrayCommand::CheckUpdates, w!("Check for updates"))),
        None,
        Some((TrayCommand::Quit, w!("Quit Tachyon"))),
    ];

    /// Sets the small and large icons on a native Tachyon window.
    pub fn apply_window_icon(hwnd: isize) {
        // Windows uses these handles for as long as any window displays the icons.
        static ICONS: OnceLock<(isize, isize)> = OnceLock::new();
        let &(small, large) = ICONS.get_or_init(|| {
            // SAFETY: a null name selects the running executable.
            let module = unsafe { GetModuleHandleW(null()) };
            let load = |size| {
                let icon = load_embedded_icon(module, size);
                if icon.is_null() {
                    // SAFETY: IDI_APPLICATION selects a shared system icon.
                    unsafe { LoadIconW(null_mut(), IDI_APPLICATION) as isize }
                } else {
                    icon as isize
                }
            };
            (load(16), load(32))
        });
        // SAFETY: WM_SETICON passes an icon handle and lets Windows validate the HWND.
        unsafe {
            SendMessageW(hwnd as HWND, WM_SETICON, ICON_SMALL as WPARAM, small);
            SendMessageW(hwnd as HWND, WM_SETICON, ICON_BIG as WPARAM, large);
        }
    }

    fn load_embedded_icon(module: HMODULE, size: i32) -> HICON {
        // SAFETY: Win32 interprets ICON_RESOURCE as an ordinal in the executable's resources.
        unsafe { LoadImageW(module, ICON_RESOURCE, IMAGE_ICON, size, size, 0) }
    }

    /// Owns the shell icon and its hidden window on the creating thread.
    pub struct TrayIcon {
        window: Rc<TrayWindow>,
    }

    struct TrayWindow {
        hwnd: Cell<HWND>,
        taskbar_created: u32,
        icon: HICON,
        sender: Sender<TrayCommand>,
        wake: Rc<dyn Fn()>,
    }

    impl TrayIcon {
        /// Creates the tray on the calling thread. Pump its messages with `DispatchMessageW`.
        /// The wake callback runs after each command is queued.
        pub fn new(sender: Sender<TrayCommand>, wake: impl Fn() + 'static) -> io::Result<Self> {
            // SAFETY: the class strings are static and the tray state outlives the window.
            unsafe {
                let module = GetModuleHandleW(null());
                if module.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
                if taskbar_created == 0 {
                    return Err(io::Error::last_os_error());
                }
                let class = WNDCLASSW {
                    lpfnWndProc: Some(window_proc),
                    hInstance: module,
                    lpszClassName: WINDOW_CLASS,
                    ..zeroed()
                };
                if RegisterClassW(&class) == 0 {
                    let err = io::Error::last_os_error();
                    if err.raw_os_error() != Some(ERROR_CLASS_ALREADY_EXISTS as i32) {
                        return Err(err);
                    }
                }
                let mut icon = load_embedded_icon(module, 16);
                if icon.is_null() {
                    icon = CopyIcon(LoadIconW(null_mut(), IDI_APPLICATION));
                }
                if icon.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let window = Rc::new(TrayWindow {
                    hwnd: Cell::new(null_mut()),
                    taskbar_created,
                    icon,
                    sender,
                    wake: Rc::new(wake),
                });
                let hwnd = CreateWindowExW(
                    0,
                    WINDOW_CLASS,
                    w!("Tachyon"),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    null_mut(),
                    null_mut(),
                    module,
                    Rc::as_ptr(&window).cast(),
                );
                if hwnd.is_null() {
                    return Err(io::Error::last_os_error());
                }
                // TaskbarCreated also covers startup when Explorer is still loading.
                add_notification(hwnd, icon);
                Ok(Self { window })
            }
        }
    }

    impl Drop for TrayIcon {
        fn drop(&mut self) {
            let hwnd = self.window.hwnd.get();
            if !hwnd.is_null() {
                // SAFETY: this thread owns the window. WM_NCDESTROY removes its shell icon.
                unsafe { DestroyWindow(hwnd) };
            }
        }
    }

    impl Drop for TrayWindow {
        fn drop(&mut self) {
            // SAFETY: LoadImageW or CopyIcon gave this window its own icon handle.
            unsafe { DestroyIcon(self.icon) };
        }
    }

    fn notification_data(hwnd: HWND) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ID,
            // SAFETY: zero is valid for the unused fields of NOTIFYICONDATAW.
            ..unsafe { zeroed() }
        }
    }

    fn add_notification(hwnd: HWND, icon: HICON) {
        let mut data = notification_data(hwnd);
        let mut tip = [0; 128];
        for (slot, ch) in tip.iter_mut().zip("Tachyon".encode_utf16()) {
            *slot = ch;
        }
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = TRAY_MESSAGE;
        data.hIcon = icon;
        data.szTip = tip;
        // SAFETY: data contains the owner window, icon, and null-terminated tooltip.
        unsafe {
            if Shell_NotifyIconW(NIM_ADD, &data) != 0 {
                data.Anonymous.uVersion = NOTIFYICON_VERSION;
                Shell_NotifyIconW(NIM_SETVERSION, &data);
            }
        }
    }

    fn show_menu(hwnd: HWND) {
        // SAFETY: the callback owns this popup menu until TrackPopupMenu returns.
        unsafe {
            let mut cursor = POINT { x: 0, y: 0 };
            if GetCursorPos(&mut cursor) == 0 {
                return;
            }
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return;
            }
            let populated = MENU_ITEMS.iter().enumerate().all(|(index, item)| {
                let (flags, id, text) = match item {
                    Some((_, text)) => (MF_STRING, index + 1, *text),
                    None => (MF_SEPARATOR, 0, null()),
                };
                AppendMenuW(menu, flags, id, text) != 0
            });
            if populated {
                SetForegroundWindow(hwnd);
                TrackPopupMenu(menu, TPM_RIGHTBUTTON, cursor.x, cursor.y, 0, hwnd, null());
                // The posted message lets the shell dismiss subsequent popup menus normally.
                PostMessageW(hwnd, WM_NULL, 0, 0);
            }
            DestroyMenu(menu);
        }
    }

    unsafe extern "system" fn window_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // SAFETY: WM_NCCREATE carries CREATESTRUCTW. User data points to the tray state
        // from creation until WM_NCDESTROY clears it on this thread.
        unsafe {
            if message == WM_NCCREATE {
                let create = &*(lparam as *const CREATESTRUCTW);
                let window = create.lpCreateParams.cast::<TrayWindow>();
                (*window).hwnd.set(hwnd);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, window as _);
            } else if let Some(window) =
                (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TrayWindow).as_ref()
            {
                let command = match message {
                    WM_NCDESTROY => {
                        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                        window.hwnd.set(null_mut());
                        Shell_NotifyIconW(NIM_DELETE, &notification_data(hwnd));
                        None
                    }
                    TRAY_MESSAGE if wparam == TRAY_ID as WPARAM => match lparam as u32 {
                        WM_LBUTTONUP => Some(TrayCommand::ShowOrToggle),
                        WM_RBUTTONUP | WM_CONTEXTMENU => {
                            show_menu(hwnd);
                            return 0;
                        }
                        _ => return 0,
                    },
                    WM_CONTEXTMENU => {
                        show_menu(hwnd);
                        return 0;
                    }
                    WM_COMMAND => (wparam & 0xffff)
                        .checked_sub(1)
                        .and_then(|index| MENU_ITEMS.get(index))
                        .and_then(|item| item.map(|(command, _)| command)),
                    _ if message == window.taskbar_created => {
                        add_notification(hwnd, window.icon);
                        return 0;
                    }
                    _ => None,
                };
                if let Some(command) = command {
                    if window.sender.send(command).is_ok() {
                        let wake = Rc::clone(&window.wake);
                        // Keep a caller's panic from unwinding into Win32.
                        let _ = catch_unwind(AssertUnwindSafe(|| wake()));
                    }
                    return 0;
                }
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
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
