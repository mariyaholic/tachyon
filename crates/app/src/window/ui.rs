//! Painting and key routing for the palette window. Colours come from `theme.rs` only.

use std::cell::Cell;
use std::sync::atomic::{AtomicU32, Ordering};

use eframe::egui::{
    self, text::LayoutJob, Align, Align2, Color32, FontData, FontDefinitions, FontFamily, FontId,
    Id, Key, Modifiers, Sense, Stroke, TextFormat, Vec2,
};

use tachyon_core::config::{ThemeFamily, ThemeSetting};
use tachyon_core::disks::{DiskDecision, DiskInfo};
use tachyon_core::query::{MatchKind, QueryResultRow};
use tachyon_core::query_lang;
use tachyon_core::update::{UpdateCheckMode, UpdateInstallPhase};

use crate::indexer::IndexJobState;
use crate::motion::Motion;
use crate::palette::{ActiveTab, Command, Key as PKey, Mods, PaletteController};
use crate::text::{ellipsize_middle, match_spans};
use crate::theme::{self, Rgb};

use super::UiMsg;

const ROW_HEIGHT: f32 = 40.0;
const MATCH_HEADER_HEIGHT: f32 = 24.0;
const NAVBAR_HEIGHT: f32 = 44.0;
const BUTTON_HEIGHT: f32 = 32.0;
static PALETTE_THREAD: AtomicU32 = AtomicU32::new(0);

fn c(rgb: Rgb) -> Color32 {
    Color32::from_rgb(rgb.0, rgb.1, rgb.2)
}

/// Archivo Regular, the palette's text face (design system `ui` family).
const ARCHIVO: &[u8] = include_bytes!("../../assets/fonts/Archivo-Regular.ttf");

/// Installs the embedded Archivo face and Windows text, symbol and Japanese fallbacks.
pub fn install_style(ctx: &egui::Context, family: ThemeFamily, setting: ThemeSetting) {
    apply_theme(ctx, family, setting);
    let mut fonts = FontDefinitions::empty();
    // Archivo (SIL OFL 1.1, `assets/fonts/OFL.txt`) leads the proportional family and acts as
    // a guaranteed fallback if system font files are unavailable.
    fonts.font_data.insert(
        "archivo".to_string(),
        std::sync::Arc::new(FontData::from_static(ARCHIVO)),
    );
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .push("archivo".to_string());
    let mut mono = Vec::new();
    for (name, file, is_mono) in [
        ("segoe", r"C:\Windows\Fonts\segoeui.ttf", false),
        ("consola", r"C:\Windows\Fonts\consola.ttf", true),
        ("segoe-symbol", r"C:\Windows\Fonts\seguisym.ttf", false),
        ("meiryo", r"C:\Windows\Fonts\meiryo.ttc", false),
    ] {
        if let Ok(bytes) = std::fs::read(file) {
            fonts.font_data.insert(
                name.to_string(),
                std::sync::Arc::new(FontData::from_owned(bytes)),
            );
            if is_mono {
                mono.push(name.to_string());
            } else {
                fonts
                    .families
                    .entry(FontFamily::Proportional)
                    .or_default()
                    .push(name.to_string());
                mono.push(name.to_string());
            }
        }
    }
    mono.push("archivo".to_string());
    fonts.families.insert(FontFamily::Monospace, mono);
    ctx.set_fonts(fonts);
}

pub fn apply_theme(ctx: &egui::Context, family: ThemeFamily, setting: ThemeSetting) {
    theme::activate(family, setting, system_uses_light_theme());
    let t = theme::active();
    let face = if t.light {
        egui::Theme::Light
    } else {
        egui::Theme::Dark
    };
    let mut v = match face {
        egui::Theme::Light => egui::Visuals::light(),
        egui::Theme::Dark => egui::Visuals::dark(),
    };
    v.panel_fill = c(t.ground);
    v.window_fill = c(t.panel);
    v.window_stroke = Stroke::new(1.0_f32, c(t.line));
    v.popup_shadow = egui::epaint::Shadow::NONE;
    // No other colour may reach the window: every field egui paints with is set from a token,
    // including the ones `Visuals::dark`/`light` would otherwise fill with their own colours.
    v.window_shadow = egui::epaint::Shadow::NONE;
    v.extreme_bg_color = c(t.input);
    v.code_bg_color = c(t.panel_2);
    v.faint_bg_color = c(t.panel);
    v.override_text_color = Some(c(t.text));
    v.hyperlink_color = c(t.accent);
    v.warn_fg_color = c(t.accent_bright);
    v.text_cursor.stroke = Stroke::new(1.0_f32, c(t.accent));
    v.selection.bg_fill = c(t.accent).gamma_multiply(0.35);
    v.selection.stroke = Stroke::new(1.0_f32, c(t.accent));
    v.error_fg_color = c(t.lining);
    for (widget, fill, line, text) in [
        (&mut v.widgets.noninteractive, t.panel, t.line, t.muted),
        (&mut v.widgets.inactive, t.panel_2, t.line, t.text),
        (&mut v.widgets.hovered, t.panel_2, t.line_strong, t.text),
        (&mut v.widgets.active, t.input, t.accent, t.text),
        (&mut v.widgets.open, t.panel_2, t.accent, t.text),
    ] {
        widget.bg_fill = c(fill);
        widget.weak_bg_fill = c(fill);
        widget.bg_stroke = Stroke::new(1.0_f32, c(line));
        widget.fg_stroke = Stroke::new(1.0_f32, c(text));
    }
    ctx.set_theme(face);
    ctx.set_visuals_of(face, v);
    ctx.request_repaint();
}

/// `AppsUseLightTheme` from the registry: `Some(true)` for light apps.
pub fn system_uses_light_theme() -> Option<bool> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let key: Vec<u16> = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let name: Vec<u16> = "AppsUseLightTheme"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut data = 0u32;
    let mut size = 4u32;
    // SAFETY: strings are NUL-terminated; `data` holds `size` bytes.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut data as *mut u32).cast(),
            &mut size,
        )
    };
    (rc == 0).then_some(data != 0)
}

/// Windows' "Animate controls and elements inside windows" setting. Off means the palette skips
/// its own motion. When the setting cannot be read, motion stays on.
pub fn client_area_animation() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION,
    };
    let mut on: i32 = 1;
    // SAFETY: SPI_GETCLIENTAREAANIMATION writes one BOOL into `on`.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            (&mut on as *mut i32).cast(),
            0,
        )
    };
    ok == 0 || on != 0
}

/// Turns off the open and close transition Windows may add to the palette window, so the only
/// motion is the palette's own. Idempotent; a failure leaves the OS default.
pub fn disable_os_transitions(hwnd: isize) {
    use windows_sys::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_TRANSITIONS_FORCEDISABLED,
    };
    let on: i32 = 1;
    // SAFETY: the attribute takes one BOOL; a stale handle makes the call fail harmlessly.
    unsafe {
        DwmSetWindowAttribute(
            hwnd as _,
            DWMWA_TRANSITIONS_FORCEDISABLED as u32,
            (&on as *const i32).cast(),
            std::mem::size_of::<i32>() as u32,
        );
    }
}

pub fn register_window_thread() {
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    // SAFETY: The call has no arguments and returns the calling thread's ID.
    PALETTE_THREAD.store(unsafe { GetCurrentThreadId() }, Ordering::Release);
}

pub fn find_window() -> Option<isize> {
    use std::ptr::null_mut;
    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId};
    let palette_thread = PALETTE_THREAD.load(Ordering::Acquire);
    if palette_thread == 0 {
        return None;
    }
    let title: Vec<u16> = super::WINDOW_TITLE
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut hwnd = null_mut();
    loop {
        // SAFETY: The title is NUL-terminated and the previous HWND came from FindWindowExW.
        hwnd = unsafe { FindWindowExW(null_mut(), hwnd, std::ptr::null(), title.as_ptr()) };
        if hwnd.is_null() {
            return None;
        }
        let mut pid = 0;
        // SAFETY: The PID output points to a writable u32.
        let thread = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        // The tray also has a Tachyon window and runs on the hotkey thread.
        if thread == palette_thread && pid == std::process::id() {
            return Some(hwnd as isize);
        }
    }
}

pub fn apply_large_window_icon(hwnd: isize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SendMessageW, ICON_BIG, ICON_SMALL, WM_GETICON, WM_SETICON,
    };

    crate::tray::apply_window_icon(hwnd);
    // SAFETY: Windows validates the HWND. The small icon remains valid while the window holds it.
    unsafe {
        if SendMessageW(hwnd as _, WM_GETICON, ICON_BIG as _, 0) != 0 {
            return;
        }
        let icon = SendMessageW(hwnd as _, WM_GETICON, ICON_SMALL as _, 0);
        if icon != 0 {
            SendMessageW(hwnd as _, WM_SETICON, ICON_BIG as _, icon);
        }
    }
}

/// Wakes a hidden viewport so the UI thread can handle the queued show request.
pub fn show_now() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IsIconic, ShowWindowAsync, SW_RESTORE, SW_SHOW,
    };
    let Some(hwnd) = find_window() else { return };
    // SAFETY: the window handle passed the process ID check.
    unsafe {
        let command = if IsIconic(hwnd as _) != 0 {
            SW_RESTORE
        } else {
            SW_SHOW
        };
        ShowWindowAsync(hwnd as _, command);
    }
}

fn window_is_drawable(hwnd: isize) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};
    // SAFETY: both calls accept a window handle and return a flag.
    unsafe { IsWindowVisible(hwnd as _) != 0 && IsIconic(hwnd as _) == 0 }
}

pub fn show_if_not_drawable() {
    if find_window().is_some_and(|hwnd| !window_is_drawable(hwnd)) {
        show_now();
    }
}

/// Moves the window to the monitor under the cursor (F12), sized in that monitor's DPI scale.
pub fn place_window(maximized: bool, width: u32, height: u32) {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, IsZoomed, SetWindowPos, SWP_NOZORDER, SWP_SHOWWINDOW,
    };

    if maximized {
        return;
    }
    let Some(hwnd) = find_window() else { return };
    // SAFETY: out-pointers are valid for the calls; the monitor handle comes from the OS.
    unsafe {
        if IsZoomed(hwnd as _) != 0 {
            return;
        }
        let mut pt = POINT { x: 0, y: 0 };
        if GetCursorPos(&mut pt) == 0 {
            return;
        }
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(mon, &mut info) == 0 {
            return;
        }
        let (mut dx, mut dy) = (96u32, 96u32);
        GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let work = crate::placement::Rect {
            left: info.rcWork.left,
            top: info.rcWork.top,
            right: info.rcWork.right,
            bottom: info.rcWork.bottom,
        };
        let rect = crate::placement::place_window_rect(work, dx, width as f32, height as f32);
        SetWindowPos(
            hwnd as _,
            std::ptr::null_mut(),
            rect.left,
            rect.top,
            rect.width(),
            rect.height(),
            SWP_NOZORDER | SWP_SHOWWINDOW,
        );
    }
}

fn consume(ctx: &egui::Context, ctl: &mut PaletteController) -> Command {
    let table: [(Modifiers, Key, PKey, Mods); 14] = [
        (
            Modifiers::CTRL | Modifiers::SHIFT,
            Key::C,
            PKey::Char('c'),
            Mods::CTRL_SHIFT,
        ),
        (Modifiers::CTRL, Key::C, PKey::Char('c'), Mods::CTRL),
        (Modifiers::CTRL, Key::O, PKey::Char('o'), Mods::CTRL),
        (Modifiers::CTRL, Key::P, PKey::Char('p'), Mods::CTRL),
        (Modifiers::CTRL, Key::Enter, PKey::Enter, Mods::CTRL),
        (Modifiers::SHIFT, Key::Enter, PKey::Enter, Mods::SHIFT),
        (Modifiers::NONE, Key::Enter, PKey::Enter, Mods::NONE),
        (Modifiers::NONE, Key::ArrowUp, PKey::Up, Mods::NONE),
        (Modifiers::NONE, Key::ArrowDown, PKey::Down, Mods::NONE),
        (Modifiers::NONE, Key::PageUp, PKey::PageUp, Mods::NONE),
        (Modifiers::NONE, Key::PageDown, PKey::PageDown, Mods::NONE),
        (Modifiers::NONE, Key::Backspace, PKey::Backspace, Mods::NONE),
        (Modifiers::NONE, Key::Tab, PKey::Down, Mods::NONE),
        (Modifiers::SHIFT, Key::Tab, PKey::Up, Mods::NONE),
    ];
    let state = &mut ctl.state;
    let mut out = Command::None;
    ctx.input_mut(|i| {
        for (m, k, pk, pm) in table {
            // Backspace only belongs to the chip when the input is empty; otherwise the text
            // field keeps it.
            if pk == PKey::Backspace && !(state.input.is_empty() && state.scope.is_some()) {
                continue;
            }
            if i.consume_key(m, k) {
                let cmd = state.handle_key(pk, pm);
                if cmd != Command::None {
                    out = cmd;
                    break;
                }
            }
        }
    });
    out
}

thread_local! {
    static DRAG_STARTED: Cell<bool> = const { Cell::new(false) };
}

pub fn reset_drag_started() {
    DRAG_STARTED.with(|d| d.set(false));
}

pub fn set_active_tab(ctx: &egui::Context, ctl: &mut PaletteController, tab: ActiveTab) {
    if tab == ctl.state.active_tab {
        return;
    }
    if tab == ActiveTab::Settings {
        ctl.state.hotkey_draft.clone_from(&ctl.config.config.hotkey);
    }
    ctl.state.active_tab = tab;
    ctx.request_repaint();
}

pub fn draw(
    ctx: &egui::Context,
    ctl: &mut PaletteController,
    motion: &mut Motion,
    requery: &mut bool,
    hide: &mut bool,
    maximized: bool,
    logo: &egui::TextureHandle,
) -> Option<UiMsg> {
    if ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::Q)) {
        return Some(UiMsg::Quit);
    }
    if ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::Comma)) {
        let tab = if ctl.state.active_tab == ActiveTab::Settings {
            ActiveTab::Search
        } else {
            ActiveTab::Settings
        };
        set_active_tab(ctx, ctl, tab);
    }
    if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
        *hide = true;
    }

    let navbar_action = draw_navbar(ctx, ctl, hide, maximized, logo);
    let frame = egui::Frame::new()
        .fill(c(theme::active().ground))
        .stroke(Stroke::new(1.0_f32, c(theme::active().line_strong)))
        .inner_margin(12.0);
    let action = egui::CentralPanel::default()
        .frame(frame)
        .show(ctx, |ui| {
            set_control_spacing(ui);
            match ctl.state.active_tab {
                ActiveTab::Search => {
                    draw_disk_prompt(ui, ctl);
                    draw_notice(ui, ctl);
                    draw_search(ui, ctl, motion, requery, hide);
                    None
                }
                ActiveTab::Disks => {
                    draw_notice(ui, ctl);
                    draw_disks(ui, ctl);
                    None
                }
                ActiveTab::Settings => {
                    draw_notice(ui, ctl);
                    draw_settings(ui, ctl, maximized)
                }
            }
        })
        .inner;
    if !maximized {
        resize_from_window_edge(ctx);
    }
    let now = std::time::Instant::now();
    paint_entrance_edge(ctx, motion.entrance(now));
    if motion.running(now) {
        ctx.request_repaint();
    }
    navbar_action.or(action)
}

fn draw_navbar(
    ctx: &egui::Context,
    ctl: &mut PaletteController,
    hide: &mut bool,
    maximized: bool,
    logo: &egui::TextureHandle,
) -> Option<UiMsg> {
    let t = theme::active();
    let navbar = egui::TopBottomPanel::top("navbar")
        .exact_height(NAVBAR_HEIGHT)
        .show_separator_line(false)
        .frame(
            egui::Frame::new()
                .fill(c(t.panel))
                .inner_margin(egui::Margin::symmetric(12, 0)),
        )
        .show(ctx, |ui| {
            set_control_spacing(ui);
            ui.horizontal_centered(|ui| {
                ui.image((logo.id(), Vec2::splat(20.0)));
                ui.label(
                    egui::RichText::new(super::WINDOW_TITLE)
                        .size(15.0)
                        .color(c(t.bright)),
                );
                ui.add_space(10.0);
                for (tab, label) in [
                    (ActiveTab::Search, "Search"),
                    (ActiveTab::Disks, "Disks"),
                    (ActiveTab::Settings, "Settings"),
                ] {
                    if choice_button(ui, label, ctl.state.active_tab == tab, 13.5).clicked() {
                        set_active_tab(ctx, ctl, tab);
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    let quit = icon_button(ui, "×", "Quit Tachyon (Ctrl+Q)");
                    let (glyph, tooltip) = if maximized {
                        ("❐", "Restore (F11)")
                    } else {
                        ("□", "Maximize (F11)")
                    };
                    let maximize = icon_button(ui, glyph, tooltip);
                    let hide_button = icon_button(ui, "—", "Hide to tray (Esc)");
                    if hide_button.clicked() {
                        *hide = true;
                    }
                    let (_, spacer) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width(), NAVBAR_HEIGHT),
                        Sense::click_and_drag(),
                    );
                    if spacer.drag_started_by(egui::PointerButton::Primary) {
                        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                    }
                    if quit.clicked() {
                        Some(UiMsg::Quit)
                    } else if maximize.clicked() || spacer.double_clicked() {
                        Some(UiMsg::ToggleMaximized)
                    } else {
                        None
                    }
                })
                .inner
            })
            .inner
        });
    let rect = navbar.response.rect;
    ctx.layer_painter(navbar.response.layer_id).hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0_f32, c(t.line)),
    );
    navbar.inner
}

fn resize_from_window_edge(ctx: &egui::Context) {
    use egui::{viewport::ResizeDirection, CursorIcon};

    let (pointer, pressed) = ctx.input(|i| (i.pointer.hover_pos(), i.pointer.primary_pressed()));
    let Some(pointer) = pointer else { return };
    let rect = ctx.screen_rect();
    let edge = |value: f32, min: f32, max: f32| {
        if value < min + 5.0 {
            -1
        } else if value >= max - 5.0 {
            1
        } else {
            0
        }
    };
    let (direction, cursor) = match (
        edge(pointer.x, rect.left(), rect.right()),
        edge(pointer.y, rect.top(), rect.bottom()),
    ) {
        (-1, -1) => (ResizeDirection::NorthWest, CursorIcon::ResizeNwSe),
        (1, -1) => (ResizeDirection::NorthEast, CursorIcon::ResizeNeSw),
        (-1, 1) => (ResizeDirection::SouthWest, CursorIcon::ResizeNeSw),
        (1, 1) => (ResizeDirection::SouthEast, CursorIcon::ResizeNwSe),
        (0, -1) => (ResizeDirection::North, CursorIcon::ResizeVertical),
        (0, 1) => (ResizeDirection::South, CursorIcon::ResizeVertical),
        (-1, 0) => (ResizeDirection::West, CursorIcon::ResizeHorizontal),
        (1, 0) => (ResizeDirection::East, CursorIcon::ResizeHorizontal),
        _ => return,
    };
    ctx.set_cursor_icon(cursor);
    if pressed {
        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(direction));
    }
}

fn draw_notice(ui: &mut egui::Ui, ctl: &mut PaletteController) {
    let Some(notice) = &ctl.state.notice else {
        return;
    };
    let t = theme::active();
    let color = if ctl.state.notice_is_error {
        t.lining
    } else {
        t.text
    };
    let dismiss = egui::Frame::new()
        .fill(c(t.panel))
        .inner_margin(egui::Margin::symmetric(10, 4))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.scope(|ui| {
                    ui.set_max_width((ui.available_width() - 42.0).max(1.0));
                    ui.add(
                        egui::Label::new(egui::RichText::new(notice).size(13.0).color(c(color)))
                            .wrap(),
                    );
                });
                icon_button(ui, "×", "Dismiss notice").clicked()
            })
            .inner
        })
        .inner;
    if dismiss {
        ctl.state.clear_notice();
    }
}

fn disk_title(disk: &DiskInfo) -> String {
    let mut details = Vec::new();
    if disk.is_system {
        details.push("System".to_owned());
    }
    if !disk.label.is_empty() && !(disk.is_system && disk.label.eq_ignore_ascii_case("system")) {
        details.push(disk.label.clone());
    }
    if let Some(bytes) = disk.total_bytes.and_then(|size| i64::try_from(size).ok()) {
        let size = crate::human_size(bytes).replace(".0 ", " ");
        details.push(size);
    }
    if details.is_empty() {
        disk.root.clone()
    } else {
        format!("{} ({})", disk.root, details.join(", "))
    }
}

fn draw_disk_prompt(ui: &mut egui::Ui, ctl: &mut PaletteController) {
    let Some(disk) = ctl.pending_disk_prompt() else {
        return;
    };
    let t = theme::active();
    egui::Frame::new()
        .fill(c(t.panel))
        .corner_radius(4_u8)
        .inner_margin(12.0)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    egui::RichText::new(format!("Index drive {} too?", disk_title(&disk)))
                        .size(13.0)
                        .color(c(t.bright)),
                );
                for (decision, label, color) in [
                    (DiskDecision::Yes, "Yes", t.accent),
                    (DiskDecision::No, "No", t.text),
                    (DiskDecision::Later, "Later", t.text),
                ] {
                    if control_button(ui, label, color).clicked() {
                        let result = ctl.decide_disk(disk.letter, decision);
                        show_settings_error(ctl, result);
                        ui.ctx().request_repaint();
                    }
                }
                if control_button(ui, "Always", t.text).clicked() {
                    let result = ctl.set_auto_index_new_disks(true);
                    show_settings_error(ctl, result);
                    ui.ctx().request_repaint();
                }
            });
        });
}

fn draw_disks(ui: &mut egui::Ui, ctl: &mut PaletteController) {
    setting_checkbox(
        ui,
        "Always index new disks",
        ctl.config.config.auto_index_new_disks,
        ctl,
        PaletteController::set_auto_index_new_disks,
    );
    draw_index_banner(ui, ctl, false);
    let t = theme::active();
    egui::ScrollArea::vertical()
        .id_salt("disks")
        .auto_shrink(false)
        .show(ui, |ui| {
            if ctl.state.disks.is_empty() {
                ui.colored_label(c(t.muted), "No fixed drives found.");
            }
            for disk in ctl.state.disks.clone() {
                ui.push_id(disk.letter, |ui| draw_disk_row(ui, ctl, &disk));
            }
        });
}

fn draw_disk_row(ui: &mut egui::Ui, ctl: &mut PaletteController, disk: &DiskInfo) {
    let t = theme::active();
    let decision = ctl.disk_decision(disk);
    egui::Frame::new()
        .fill(c(t.panel))
        .corner_radius(4_u8)
        .inner_margin(egui::Margin::symmetric(12, 6))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    let reindex = ui.add_enabled_ui(!ctl.indexer.is_running(), |ui| {
                        control_button(ui, "Re-index", t.text)
                    });
                    if reindex.inner.clicked() && !ctl.reindex_disk(disk.letter) {
                        ctl.state
                            .set_notice(format!("Could not re-index drive {}.", disk.root), true);
                    }
                    ui.add_space(6.0);
                    ui.scope(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        for (choice, label) in [
                            (DiskDecision::Later, "Later"),
                            (DiskDecision::No, "No"),
                            (DiskDecision::Yes, "Yes"),
                        ] {
                            if disk.is_system && choice == DiskDecision::Later {
                                continue;
                            }
                            let selected = decision == Some(choice);
                            if choice_button(ui, label, selected, 13.0).clicked() {
                                let result = ctl.save_disk_decision(disk.letter, choice);
                                show_settings_error(ctl, result);
                                ui.ctx().request_repaint();
                            }
                        }
                    });
                    let title = disk_title(disk);
                    ui.with_layout(egui::Layout::left_to_right(Align::Center), |ui| {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(&title).size(13.0).color(c(t.bright)),
                            )
                            .truncate(),
                        )
                        .on_hover_text(title);
                    });
                });
            });
        });
}

fn draw_search(
    ui: &mut egui::Ui,
    ctl: &mut PaletteController,
    motion: &mut Motion,
    requery: &mut bool,
    hide: &mut bool,
) {
    let now = std::time::Instant::now();
    let prev_selected = ctl.state.selected;
    let cmd = consume(ui.ctx(), ctl);
    let mut run_search = std::mem::take(requery);
    match cmd {
        Command::None => {}
        Command::Hide => *hide = true,
        Command::Requery => run_search = true,
        Command::ClearScope => {
            ctl.set_scope(None);
            run_search = true;
        }
        Command::LoadMore => {
            if let Err(e) = ctl.load_more() {
                ctl.state.set_notice(e.to_string(), true);
            }
        }
        verb => {
            let mut runner = super::runner();
            match ctl.perform(verb, &mut runner) {
                Ok(()) if verb != Command::TogglePin => *hide = true,
                Ok(()) => {}
                Err(e) => ctl.state.set_notice(e.to_string(), true),
            }
        }
    }

    ui.horizontal(|ui| {
        if let Some(s) = &ctl.state.scope {
            ui.label(
                egui::RichText::new(format!("in {}", s.label))
                    .color(c(theme::active().secondary))
                    .background_color(c(theme::active().panel_2)),
            );
        }
        let id = Id::new("search");
        let resp = ui.add(
            egui::TextEdit::singleline(&mut ctl.state.input)
                .id(id)
                .hint_text("Search")
                .desired_width(f32::INFINITY)
                .font(FontId::proportional(18.0)),
        );
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, true, "Search"));
        ui.memory_mut(|m| m.request_focus(id));
        if resp.changed() {
            ctl.state.on_input_edited();
            run_search = true;
        }
    });
    if run_search {
        if let Err(e) = ctl.search() {
            ctl.state.set_notice(e.to_string(), true);
        }
        // A new result list is a new page: the selection appears on it, it does not travel.
        motion.snap(ctl.state.selected);
    }
    motion.select(ctl.state.selected, now);
    draw_index_banner(ui, ctl, false);
    if ctl.index_ready() && ctl.state.input.trim().is_empty() {
        ui.label(
            egui::RichText::new(
                "Try report pdf · ext:png · in:downloads. Typos and acronyms work.",
            )
            .color(c(theme::active().muted))
            .small(),
        );
    }
    ui.add_space(6.0);

    let footer_h = if ctl.state.available_update.is_some() {
        46.0
    } else {
        22.0
    };
    let list_h = (ui.available_height() - footer_h).max(0.0);
    let plan = query_lang::parse(&ctl.state.input);
    let mut clicked: Option<(usize, bool)> = None;
    egui::ScrollArea::vertical()
        .max_height(list_h)
        .auto_shrink(false)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            if let Some(t) = ctl.state.empty_text().filter(|_| ctl.index_ready()) {
                ui.colored_label(c(theme::active().muted), t);
            }
            if !ctl.state.results.is_empty() {
                let origin = ui.cursor().min;
                let selection = motion.selection(now);
                let header_offset = (0..ctl.state.results.len())
                    .filter(|&i| starts_smart_section(&ctl.state.results, i))
                    .map(|i| (selection - (i as f32 - 1.0)).clamp(0.0, 1.0))
                    .sum::<f32>()
                    * MATCH_HEADER_HEIGHT;
                let y = origin.y + selection * ROW_HEIGHT + header_offset;
                let row_rect = egui::Rect::from_min_size(
                    egui::pos2(origin.x, y),
                    Vec2::new(ui.available_width(), ROW_HEIGHT),
                );
                paint_selection(ui, row_rect, motion.entrance(now));
            }
            for (i, row) in ctl.state.results.iter().enumerate() {
                if starts_smart_section(&ctl.state.results, i) {
                    draw_smart_header(ui);
                }
                let selected = i == ctl.state.selected;
                let pinned = ctl.state.is_pinned(row);
                let (rect, resp) = ui.allocate_exact_size(
                    Vec2::new(ui.available_width(), ROW_HEIGHT),
                    Sense::click_and_drag(),
                );
                paint_row(ui, rect, row, &plan, pinned);
                resp.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::Button,
                        true,
                        format!(
                            "{}, {}",
                            row.name,
                            tachyon_core::access::parent_dir(&row.path)
                        ),
                    )
                });
                if selected && ctl.state.selected != prev_selected {
                    resp.scroll_to_me(Some(Align::Center));
                }
                if resp.clicked() {
                    clicked = Some((i, resp.double_clicked()));
                }
                if resp.double_clicked() {
                    clicked = Some((i, true));
                }
                drag_out_if_needed(ui, &resp, row);
            }
        });
    if let Some((i, open)) = clicked {
        ctl.state.selected = i;
        if open {
            let mut runner = super::runner();
            match ctl.perform(Command::Open, &mut runner) {
                Ok(()) => *hide = true,
                Err(e) => ctl.state.set_notice(e.to_string(), true),
            }
        }
    }

    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(ctl.state.status_line())
                .color(c(theme::active().muted))
                .small(),
        );
        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
            let mut count = ctl.state.count_text();
            if ctl.state.sizes_partial {
                count.push_str(" (sizes still loading)");
            }
            let r = ui.label(
                egui::RichText::new(count)
                    .color(c(theme::active().muted))
                    .small(),
            );
            ui.ctx()
                .accesskit_node_builder(r.id, |b| b.set_live(egui::accesskit::Live::Polite));
        });
    });
    if ctl.state.available_update.is_some() {
        ui.horizontal(|ui| draw_update_footer(ui, ctl));
    }
}

fn starts_smart_section(rows: &[QueryResultRow], i: usize) -> bool {
    rows[i].match_kind == MatchKind::Smart
        && (i == 0 || rows[i - 1].match_kind == MatchKind::Literal)
}

fn draw_smart_header(ui: &mut egui::Ui) {
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), MATCH_HEADER_HEIGHT),
        Sense::hover(),
    );
    ui.painter().text(
        egui::pos2(rect.left() + 12.0, rect.center().y),
        Align2::LEFT_CENTER,
        "Close matches",
        FontId::proportional(12.0),
        c(theme::active().muted),
    );
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, "Close matches"));
}

fn draw_settings(ui: &mut egui::Ui, ctl: &mut PaletteController, maximized: bool) -> Option<UiMsg> {
    let t = theme::active();
    egui::ScrollArea::vertical()
        .id_salt("settings")
        .auto_shrink(false)
        .show(ui, |ui| {
            let mut action = None;
            ui.heading("Appearance");
            ui.horizontal_wrapped(|ui| {
                let mut family = ctl.config.config.theme_family;
                ui.label("Theme family");
                for choice in ThemeFamily::ALL {
                    if choice_button(ui, choice.name(), family == choice, 13.0).clicked() {
                        family = choice;
                    }
                }
                if family != ctl.config.config.theme_family {
                    let result = ctl.set_theme_family(family);
                    show_settings_error(ctl, result);
                }
            });
            ui.horizontal_wrapped(|ui| {
                let mut setting = ctl.config.config.theme;
                ui.label("Color mode");
                for (choice, label) in [
                    (ThemeSetting::System, "System"),
                    (ThemeSetting::Dark, "Dark"),
                    (ThemeSetting::Light, "Light"),
                ] {
                    if choice_button(ui, label, setting == choice, 13.0).clicked() {
                        setting = choice;
                    }
                }
                if setting != ctl.config.config.theme {
                    let result = ctl.set_theme(setting);
                    show_settings_error(ctl, result);
                }
            });

            ui.separator();
            ui.heading("Window size");
            ui.horizontal_wrapped(|ui| {
                let cfg = &ctl.config.config;
                let current = (cfg.window_width, cfg.window_height);
                for (width, height, label) in [
                    (680, 480, "Compact (680×480)"),
                    (860, 580, "Standard (860×580)"),
                    (1080, 700, "Wide (1080×700)"),
                ] {
                    let selected = !maximized && current == (width, height);
                    if choice_button(ui, label, selected, 13.0).clicked() {
                        action = Some(UiMsg::SetWindowSize {
                            width,
                            height,
                            maximized: false,
                        });
                    }
                }
                if choice_button(ui, "Maximized", maximized, 13.0).clicked() {
                    action = Some(UiMsg::SetWindowSize {
                        width: current.0,
                        height: current.1,
                        maximized: true,
                    });
                }
            });

            ui.separator();
            ui.heading("Behavior");
            setting_checkbox(
                ui,
                "Hide when clicking outside",
                ctl.config.config.hide_on_blur,
                ctl,
                PaletteController::set_hide_on_blur,
            );
            setting_checkbox(
                ui,
                "Start hidden at sign-in",
                ctl.config.config.autostart,
                ctl,
                PaletteController::set_autostart,
            );
            ui.horizontal(|ui| {
                ui.label("Global hotkey");
                let field = ui.add(
                    egui::TextEdit::singleline(&mut ctl.state.hotkey_draft).desired_width(160.0),
                );
                field.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, true, "Global hotkey")
                });
                if control_button(ui, "Apply", t.accent).clicked() {
                    let raw = ctl.state.hotkey_draft.clone();
                    match ctl.set_hotkey(&raw) {
                        Ok(binding) => {
                            action = Some(UiMsg::Rebind(binding));
                        }
                        Err(error) => ctl.state.set_notice(error.to_string(), true),
                    }
                }
            });

            ui.separator();
            ui.heading("Updates");
            ui.horizontal_wrapped(|ui| {
                let mut mode = ctl.config.config.update_check;
                for (choice, label) in [
                    (UpdateCheckMode::Daily, "Daily"),
                    (UpdateCheckMode::Weekly, "Weekly"),
                    (UpdateCheckMode::Off, "Off"),
                ] {
                    if choice_button(ui, label, mode == choice, 13.0).clicked() {
                        mode = choice;
                    }
                }
                if mode != ctl.config.config.update_check {
                    let result = ctl.set_update_policy(mode);
                    show_settings_error(ctl, result);
                }
                if ui
                    .add_enabled_ui(!ctl.manual_update_pending(), |ui| {
                        control_button(ui, "Check now", t.accent)
                    })
                    .inner
                    .clicked()
                {
                    ctl.trigger_manual_update_check();
                }
            });
            if ctl.state.available_update.is_some() {
                ui.horizontal(|ui| draw_update_footer(ui, ctl));
            }

            ui.separator();
            ui.heading("Windows integrations");
            setting_checkbox(
                ui,
                "Folder right-click menu",
                ctl.config.config.context_menu,
                ctl,
                PaletteController::set_context_menu,
            );
            setting_checkbox(
                ui,
                "Intercept Win+S / Win+F",
                ctl.config.config.intercept_win_search,
                ctl,
                PaletteController::set_intercept_win_search,
            );
            setting_checkbox(
                ui,
                "Default Apps (search-ms:)",
                ctl.config.config.default_app,
                ctl,
                PaletteController::set_default_app,
            );

            ui.separator();
            ui.heading("Index");
            draw_index_banner(ui, ctl, true);
            if control_button(ui, "Open config file", t.text).clicked() {
                let result = open_config_file(&ctl.paths.config);
                show_settings_error(ctl, result);
            }
            action
        })
        .inner
}

fn setting_checkbox(
    ui: &mut egui::Ui,
    label: &str,
    mut value: bool,
    ctl: &mut PaletteController,
    set: fn(&mut PaletteController, bool) -> tachyon_core::exit::Result<()>,
) {
    if ui
        .checkbox(&mut value, egui::RichText::new(label).size(13.0))
        .changed()
    {
        let result = set(ctl, value);
        show_settings_error(ctl, result);
    }
}

fn show_settings_error(ctl: &mut PaletteController, result: tachyon_core::exit::Result<()>) {
    if let Err(error) = result {
        ctl.state.set_notice(error.to_string(), true);
    }
}

fn open_config_file(path: &std::path::Path) -> tachyon_core::exit::Result<()> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|source| tachyon_core::exit::Error::Io {
            context: "open settings file",
            source,
        })?;
    std::process::Command::new("notepad.exe")
        .arg(path)
        .spawn()
        .map_err(|source| tachyon_core::exit::Error::Io {
            context: "launch Notepad",
            source,
        })?;
    Ok(())
}

fn draw_index_banner(ui: &mut egui::Ui, ctl: &mut PaletteController, settings: bool) {
    let t = theme::active();
    match ctl.index_job_state() {
        IndexJobState::Indexing { attempt, detail } => {
            ui.colored_label(c(t.accent), format!("{detail}… (attempt {attempt})"));
        }
        IndexJobState::Failed {
            message,
            next_retry_at,
            ..
        } => {
            ui.add(egui::Label::new(egui::RichText::new(&message).color(c(t.lining))).truncate())
                .on_hover_text(message);
            ui.horizontal(|ui| {
                if control_button(ui, "Retry indexing", t.accent).clicked() {
                    ctl.retry_indexing();
                }
                if let Some(deadline) = next_retry_at {
                    let seconds = (deadline - chrono::Utc::now().timestamp()).max(0);
                    ui.colored_label(c(t.muted), format!("Retry in {seconds}s"));
                }
            });
        }
        IndexJobState::Idle | IndexJobState::Succeeded { .. } => {
            if settings || !ctl.index_ready() {
                ui.horizontal(|ui| {
                    if !ctl.index_ready() {
                        ui.colored_label(c(t.muted), "No files indexed yet");
                    }
                    let label = if settings {
                        "Re-index now"
                    } else {
                        "Index now"
                    };
                    if control_button(ui, label, t.accent).clicked() {
                        ctl.start_indexing();
                    }
                });
            }
        }
    }
}

fn draw_update_footer(ui: &mut egui::Ui, ctl: &mut PaletteController) {
    let Some(avail) = &ctl.state.available_update else {
        return;
    };
    let theme = theme::active();
    let version = avail.version;
    let phase = ctl.update_install_phase();
    let progress = match &phase {
        UpdateInstallPhase::Downloading => Some("Downloading"),
        UpdateInstallPhase::Verifying => Some("Verifying"),
        UpdateInstallPhase::Installing => Some("Installing"),
        UpdateInstallPhase::Idle | UpdateInstallPhase::Error(_) => None,
    };
    if let Some(progress) = progress {
        ui.label(
            egui::RichText::new(format!("{progress} v{version}…"))
                .color(c(theme.accent))
                .small(),
        );
        return;
    }

    let action = if phase == UpdateInstallPhase::Idle {
        format!("Update to v{version}")
    } else {
        "Retry".into()
    };
    if control_button(ui, action, theme.accent).clicked() {
        ctl.start_one_click_update();
        ui.ctx().request_repaint();
    }
    if control_button(ui, "Notes", theme.text).clicked() {
        ui.ctx()
            .open_url(egui::OpenUrl::new_tab(&avail.release_url));
    }
    if icon_button(ui, "×", "Dismiss update").clicked() {
        if let Err(err) = ctl.dismiss_available_update() {
            ctl.state.set_notice(err.to_string(), true);
        }
        return;
    }
    if let UpdateInstallPhase::Error(error) = phase {
        let detail = error.lines().next().unwrap_or_default();
        ui.add(
            egui::Label::new(
                egui::RichText::new(format!("Update failed ({detail})"))
                    .color(c(theme.lining))
                    .small(),
            )
            .truncate(),
        )
        .on_hover_text(error);
    }
}

fn set_control_spacing(ui: &mut egui::Ui) {
    let spacing = ui.spacing_mut();
    spacing.button_padding = Vec2::new(12.0, 6.0);
    spacing.interact_size.y = BUTTON_HEIGHT;
}

fn button(label: impl Into<String>, color: Rgb, size: f32) -> egui::Button<'static> {
    egui::Button::new(egui::RichText::new(label).size(size).color(c(color)))
        .min_size(Vec2::new(0.0, BUTTON_HEIGHT))
        .fill(c(theme::active().panel_2))
        .corner_radius(4_u8)
}

fn control_button(ui: &mut egui::Ui, label: impl Into<String>, color: Rgb) -> egui::Response {
    ui.add(button(label, color, 13.0))
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn choice_button(ui: &mut egui::Ui, label: &str, selected: bool, size: f32) -> egui::Response {
    let t = theme::active();
    let color = if selected { t.accent } else { t.text };
    ui.add(button(label, color, size).selected(selected))
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn icon_button(ui: &mut egui::Ui, glyph: &str, tooltip: &str) -> egui::Response {
    let response = ui
        .add(button(glyph, theme::active().text, 14.0).min_size(Vec2::new(36.0, BUTTON_HEIGHT)))
        .on_hover_text(tooltip)
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, tooltip));
    response
}

fn drag_out_if_needed(ui: &egui::Ui, resp: &egui::Response, row: &QueryResultRow) {
    let released = ui.input(|i| i.pointer.any_released());
    if released {
        reset_drag_started();
    }
    if !resp.dragged() || DRAG_STARTED.with(Cell::get) {
        return;
    }
    let far = ui.input(
        |i| match (i.pointer.press_origin(), i.pointer.latest_pos()) {
            (Some(a), Some(b)) => (a - b).length() > 8.0,
            _ => false,
        },
    );
    if far {
        DRAG_STARTED.with(|d| d.set(true));
        if let Some(hwnd) = find_window() {
            let _ = crate::shell::drag_out(hwnd, std::path::Path::new(&row.path));
        }
        reset_drag_started();
    }
}

/// The selected row's fill and accent bar, drawn under the rows at the slide position. During the
/// entrance the bar grows down from the top with the edge streak.
fn paint_selection(ui: &egui::Ui, rect: egui::Rect, entrance: f32) {
    let p = ui.painter();
    p.rect_filled(rect, 4.0, c(theme::active().panel_2));
    let bar = egui::Rect::from_min_size(rect.min, Vec2::new(3.0, rect.height() * entrance));
    p.rect_filled(bar, 1.0, c(theme::active().accent));
}

/// The 2px accent edge across the top of the window: it draws in from the left on show and then
/// stays as the window's top edge.
fn paint_entrance_edge(ctx: &egui::Context, entrance: f32) {
    let screen = ctx.screen_rect();
    let edge = egui::Rect::from_min_size(screen.min, Vec2::new(screen.width() * entrance, 2.0));
    ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        Id::new("entrance-edge"),
    ))
    .rect_filled(edge, 0.0, c(theme::active().accent));
}

fn paint_row(
    ui: &egui::Ui,
    rect: egui::Rect,
    row: &QueryResultRow,
    plan: &query_lang::QueryPlan,
    pinned: bool,
) {
    let p = ui.painter();
    let left = rect.left() + 12.0;

    let mut job = LayoutJob::default();
    let mut at = 0;
    let base = TextFormat {
        font_id: FontId::proportional(15.0),
        color: c(theme::active().text),
        ..Default::default()
    };
    let hit = TextFormat {
        color: c(theme::active().accent_bright),
        underline: Stroke::new(1.0_f32, c(theme::active().accent)),
        ..base.clone()
    };
    for r in match_spans(&row.name, plan) {
        if r.start > at {
            job.append(&row.name[at..r.start], 0.0, base.clone());
        }
        job.append(&row.name[r.clone()], 0.0, hit.clone());
        at = r.end;
    }
    if at < row.name.len() {
        job.append(&row.name[at..], 0.0, base);
    }
    job.wrap.max_rows = 1;
    job.wrap.max_width = (rect.width() - 190.0).max(60.0);
    let galley = ui.fonts(|f| f.layout_job(job));
    p.galley(
        egui::pos2(left, rect.top() + 3.0),
        galley,
        c(theme::active().text),
    );

    let folder = tachyon_core::access::parent_dir(&row.path);
    let chars = ((rect.width() - 200.0) / 6.5).max(12.0) as usize;
    p.text(
        egui::pos2(left, rect.bottom() - 4.0),
        Align2::LEFT_BOTTOM,
        ellipsize_middle(folder, chars),
        FontId::proportional(11.5),
        c(theme::active().muted),
    );

    let mut right = rect.right() - 8.0;
    let mut put = |text: String, color: Rgb| {
        let r = p.text(
            egui::pos2(right, rect.center().y),
            Align2::RIGHT_CENTER,
            text,
            FontId::proportional(11.5),
            c(color),
        );
        right = r.left() - 10.0;
    };
    if let Some(m) = row
        .mtime
        .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
    {
        put(m.format("%Y-%m-%d").to_string(), theme::active().muted);
    }
    if let Some(s) = row.size.filter(|_| row.kind != "dir") {
        put(crate::human_size(s), theme::active().muted);
    }
    if tachyon_core::attrs::is_cloud_placeholder(row.attrs) {
        put("cloud".to_string(), theme::active().secondary);
    }
    if pinned {
        put("pinned".to_string(), theme::active().accent);
    }
}
