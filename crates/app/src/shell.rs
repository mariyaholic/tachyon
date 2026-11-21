//! Shell COM helpers for the palette (Windows only): the Open with handler list (F08), data
//! objects for drag-out (F16) and Explorer folder lookup (F22).
//!
//! These calls are compile-checked on Linux and need a Windows run to verify behaviour.

use std::path::Path;

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, IDataObject, CLSCTX_ALL,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{
    BHID_DataObject, IShellItem, IShellWindows, IWebBrowser2, SHAssocEnumHandlers,
    SHCreateItemFromParsingName, SHOpenWithDialog, ShellWindows, ASSOC_FILTER_RECOMMENDED,
    OAIF_ALLOW_REGISTRATION, OAIF_EXEC, OPENASINFO,
};

use tachyon_core::exit::{Error, Result};

use crate::actions::OpenWithHandler;

fn com_err(context: &'static str, e: windows::core::Error) -> Error {
    Error::Io {
        context,
        source: std::io::Error::other(e.to_string()),
    }
}

/// Initialises COM for the calling thread (single-threaded apartment). Safe to call repeatedly.
pub fn init_com() {
    // SAFETY: plain COM initialisation. Repeated calls return S_FALSE, which is fine.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
}

fn pwstr_to_string(p: windows::core::PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: the shell returned a NUL-terminated string allocated with CoTaskMemAlloc.
    let s = unsafe { p.to_string().unwrap_or_default() };
    // SAFETY: freeing the shell-allocated string once.
    unsafe { CoTaskMemFree(Some(p.0.cast())) };
    s
}

/// Recommended handlers for the file's extension.
pub fn list_open_with(path: &Path) -> Result<Vec<OpenWithHandler>> {
    init_com();
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    if ext.is_empty() {
        return Ok(Vec::new());
    }
    let ext = HSTRING::from(ext);
    // SAFETY: `ext` outlives the call.
    let en = unsafe { SHAssocEnumHandlers(PCWSTR(ext.as_ptr()), ASSOC_FILTER_RECOMMENDED) }
        .map_err(|e| com_err("SHAssocEnumHandlers", e))?;
    let mut out = Vec::new();
    loop {
        let mut slot = [None];
        let mut fetched = 0u32;
        // SAFETY: `slot` and `fetched` are valid for the call.
        let r = unsafe { en.Next(&mut slot, Some(&mut fetched)) };
        if r.is_err() || fetched == 0 {
            break;
        }
        let Some(h) = slot[0].take() else { break };
        // SAFETY: `h` is a live COM interface.
        let (name, ui) = unsafe { (h.GetName(), h.GetUIName()) };
        if let (Ok(name), Ok(ui)) = (name, ui) {
            out.push(OpenWithHandler {
                name: pwstr_to_string(name),
                ui_name: pwstr_to_string(ui),
            });
        }
    }
    Ok(out)
}

/// Data object (`IDataObject`) for one file, as Explorer would hand to a drop target.
pub fn data_object_for(path: &Path) -> Result<IDataObject> {
    init_com();
    let wide = HSTRING::from(path.as_os_str());
    // SAFETY: `wide` outlives the calls.
    let item: IShellItem = unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None) }
        .map_err(|e| com_err("SHCreateItemFromParsingName", e))?;
    // SAFETY: `item` is live; BHID_DataObject is a valid handler id.
    unsafe { item.BindToHandler(None, &BHID_DataObject) }
        .map_err(|e| com_err("BindToHandler(BHID_DataObject)", e))
}

/// Opens the file with the handler whose UI name is `ui_name`.
pub fn invoke_open_with(path: &Path, ui_name: &str) -> Result<()> {
    init_com();
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let ext = HSTRING::from(ext);
    // SAFETY: `ext` outlives the call.
    let en = unsafe { SHAssocEnumHandlers(PCWSTR(ext.as_ptr()), ASSOC_FILTER_RECOMMENDED) }
        .map_err(|e| com_err("SHAssocEnumHandlers", e))?;
    loop {
        let mut slot = [None];
        let mut fetched = 0u32;
        // SAFETY: `slot` and `fetched` are valid for the call.
        let r = unsafe { en.Next(&mut slot, Some(&mut fetched)) };
        if r.is_err() || fetched == 0 {
            break;
        }
        let Some(h) = slot[0].take() else { break };
        // SAFETY: `h` is a live COM interface.
        let Ok(ui) = (unsafe { h.GetUIName() }) else {
            continue;
        };
        if pwstr_to_string(ui) == ui_name {
            let data = data_object_for(path)?;
            // SAFETY: `h` and `data` are live.
            return unsafe { h.Invoke(&data) }.map_err(|e| com_err("IAssocHandler::Invoke", e));
        }
    }
    Err(Error::NotFound(format!(
        "no open-with handler named {ui_name}"
    )))
}

/// System "Open with" dialog, the fallback when no handler list is available.
pub fn open_with_dialog(path: &Path) -> Result<()> {
    init_com();
    let file = HSTRING::from(path.as_os_str());
    let info = OPENASINFO {
        pcszFile: PCWSTR(file.as_ptr()),
        pcszClass: PCWSTR::null(),
        oaifInFlags: OAIF_EXEC | OAIF_ALLOW_REGISTRATION,
    };
    // SAFETY: `info` and `file` outlive the call.
    unsafe { SHOpenWithDialog(None, &info) }.map_err(|e| com_err("SHOpenWithDialog", e))
}

/// Folder shown by the Explorer window whose top-level handle is `hwnd` (`IShellWindows`).
pub fn explorer_folder_for(hwnd: isize) -> Option<String> {
    init_com();
    // SAFETY: standard COM activation of the shell windows collection.
    let windows: IShellWindows =
        unsafe { CoCreateInstance(&ShellWindows, None, CLSCTX_ALL) }.ok()?;
    // SAFETY: `windows` is live.
    let count = unsafe { windows.Count() }.ok()?;
    for i in 0..count {
        let idx = VARIANT::from(i);
        // SAFETY: `idx` is a valid VARIANT.
        let Ok(disp) = (unsafe { windows.Item(&idx) }) else {
            continue;
        };
        let Ok(browser) = windows::core::Interface::cast::<IWebBrowser2>(&disp) else {
            continue;
        };
        // SAFETY: `browser` is live.
        let Ok(h) = (unsafe { browser.HWND() }) else {
            continue;
        };
        if h.0 != hwnd {
            continue;
        }
        // SAFETY: `browser` is live.
        let url = unsafe { browser.LocationURL() }.ok()?.to_string();
        return crate::scope::file_url_to_path(&url);
    }
    None
}

/// Window class name of `hwnd`.
pub fn class_name(hwnd: HWND) -> String {
    use windows::Win32::UI::WindowsAndMessaging::GetClassNameW;
    let mut buf = [0u16; 256];
    // SAFETY: `buf` is valid for its length.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// Starts a drag-and-drop of `path` out of the palette (`SHDoDragDrop`). Returns when the drop
/// ends. Runs the OLE modal loop on the calling (UI) thread.
pub fn drag_out(hwnd: isize, path: &Path) -> Result<()> {
    use windows::Win32::System::Ole::{IDropSource, DROPEFFECT_COPY, DROPEFFECT_LINK};
    use windows::Win32::UI::Shell::SHDoDragDrop;
    let data = data_object_for(path)?;
    // SAFETY: `data` is live; a null drop source selects the shell's default.
    unsafe {
        SHDoDragDrop(
            Some(HWND(hwnd as *mut _)),
            &data,
            None::<&IDropSource>,
            DROPEFFECT_COPY | DROPEFFECT_LINK,
        )
    }
    .map(|_| ())
    .map_err(|e| com_err("SHDoDragDrop", e))
}
