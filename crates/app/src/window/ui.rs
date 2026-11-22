//! Painting and key routing for the palette window. Colours come from `theme.rs` only.

use std::cell::Cell;

use eframe::egui::{
    self, text::LayoutJob, Align, Color32, FontData, FontDefinitions, FontFamily, FontId, Id, Key,
    Modifiers, Sense, Stroke, TextFormat, Vec2,
};

use tachyon_core::config::{ThemeFamily, ThemeSetting};
use tachyon_core::query::QueryResultRow;
use tachyon_core::query_lang;
use tachyon_core::update::UpdateInstallPhase;

use crate::motion::Motion;
use crate::palette::{Command, Key as PKey, Mods, PaletteController};
use crate::scope;
use crate::text::{ellipsize_middle, match_spans};
use crate::theme::{self, Rgb};

const ROW_HEIGHT: f32 = 40.0;

fn c(rgb: Rgb) -> Color32 {
    Color32::from_rgb(rgb.0, rgb.1, rgb.2)
}

/// Archivo Regular, the palette's text face (design system `ui` family).
const ARCHIVO: &[u8] = include_bytes!("../../assets/fonts/Archivo-Regular.ttf");

/// Installs visuals and fonts: the embedded Archivo face first, then the installed Segoe UI and
/// Meiryo (Japanese) as fallbacks for glyphs Archivo lacks.
pub fn install_style(ctx: &egui::Context, family: ThemeFamily, setting: ThemeSetting) {
    let t = theme::activate(family, setting, system_uses_light_theme());
    let mut v = if t.light {
        egui::Visuals::light()
    } else {
        egui::Visuals::dark()
    };
    v.panel_fill = c(theme::active().ground);
    v.window_fill = c(theme::active().panel);
    v.window_stroke = Stroke::new(1.0_f32, c(theme::active().line));
    v.popup_shadow = egui::epaint::Shadow::NONE;
    v.extreme_bg_color = c(theme::active().input);
    v.faint_bg_color = c(theme::active().panel);
    v.override_text_color = Some(c(theme::active().text));
    v.hyperlink_color = c(theme::active().accent);
    v.selection.bg_fill = c(theme::active().accent).gamma_multiply(0.35);
    v.selection.stroke = Stroke::new(1.0_f32, c(theme::active().accent));
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, c(theme::active().line));
    v.widgets.inactive.bg_fill = c(theme::active().panel_2);
    v.widgets.hovered.bg_fill = c(theme::active().panel_2);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, c(theme::active().line_strong));
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, c(theme::active().accent));
    v.error_fg_color = c(theme::active().lining);
    // egui keeps a dark and a light style and, by default, follows the OS theme between them.
    // Pin it to the face resolved above and style that face, or an OS in light mode swaps in
    // egui's own unstyled light style (white input box, blue focus ring).
    let face = if t.light {
        egui::Theme::Light
    } else {
        egui::Theme::Dark
    };
    ctx.set_theme(face);
    ctx.set_visuals_of(face, v);

    let mut fonts = FontDefinitions::default();
    for (name, file) in [
        ("segoe", r"C:\Windows\Fonts\segoeui.ttf"),
        ("meiryo", r"C:\Windows\Fonts\meiryo.ttc"),
    ] {
        if let Ok(bytes) = std::fs::read(file) {
            fonts.font_data.insert(
                name.to_string(),
                std::sync::Arc::new(FontData::from_owned(bytes)),
            );
            for fam in [FontFamily::Proportional, FontFamily::Monospace] {
                fonts
                    .families
                    .entry(fam)
                    .or_default()
                    .push(name.to_string());
            }
        }
    }
    if let Some(list) = fonts.families.get_mut(&FontFamily::Proportional) {
        if let Some(pos) = list.iter().position(|n| n == "segoe") {
            let f = list.remove(pos);
            list.insert(0, f);
        }
    }
    // Archivo (SIL OFL 1.1, `assets/fonts/OFL.txt`) is embedded and leads the proportional
    // family; Segoe UI and Meiryo stay behind it for glyphs Archivo lacks, Japanese included.
    fonts.font_data.insert(
        "archivo".to_string(),
        std::sync::Arc::new(FontData::from_static(ARCHIVO)),
    );
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, "archivo".to_string());
    ctx.set_fonts(fonts);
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

pub fn find_window() -> Option<isize> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowThreadProcessId};
    let title: Vec<u16> = super::WINDOW_TITLE
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `title` is NUL-terminated.
    let h = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
    if h.is_null() {
        return None;
    }
    let mut pid = 0;
    // The PID output points to a writable u32.
    unsafe { GetWindowThreadProcessId(h, &mut pid) };
    (pid == std::process::id()).then_some(h as isize)
}

/// Shows the window and takes the foreground from the calling thread. The hotkey and
/// second-launch threads call this themselves: the window starts hidden, and a hidden viewport
/// may not run `update`, which is where the `UiMsg::Show` message is handled. Once the window is
/// visible, `update` runs and applies the message (`on_show`, scope, focus request).
///
/// Windows-unverified: needs a run on Windows to confirm that a window created hidden shows and
/// takes focus this way.
pub fn show_now() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, ShowWindow, SW_RESTORE, SW_SHOW};
    let Some(hwnd) = find_window() else { return };
    place_window();
    // The handle came from FindWindowW and passed the process ID check.
    unsafe {
        let command = if IsIconic(hwnd as _) != 0 {
            SW_RESTORE
        } else {
            SW_SHOW
        };
        ShowWindow(hwnd as _, command);
    }
    crate::focus::acquire_focus(&mut crate::focus::WinFocus, hwnd);
}

/// Moves the window to the monitor under the cursor (F12), sized in that monitor's DPI scale.
pub fn place_window() {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, SetWindowPos, HWND_TOPMOST, SWP_SHOWWINDOW,
    };

    let Some(hwnd) = find_window() else { return };
    // SAFETY: out-pointers are valid for the calls; the monitor handle comes from the OS.
    unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(mon, &mut info) == 0 {
            return;
        }
        let (mut dx, mut dy) = (96u32, 96u32);
        GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let scale = dx as f32 / 96.0;
        let work = crate::placement::Rect {
            left: info.rcWork.left,
            top: info.rcWork.top,
            right: info.rcWork.right,
            bottom: info.rcWork.bottom,
        };
        let logical = (
            crate::placement::LOGICAL_WIDTH,
            crate::placement::LOGICAL_HEIGHT,
        );
        let (x, y) = crate::placement::place(work, logical, scale);
        SetWindowPos(
            hwnd as _,
            HWND_TOPMOST,
            x,
            y,
            (logical.0 * scale).round() as i32,
            (logical.1 * scale).round() as i32,
            SWP_SHOWWINDOW,
        );
    }
}

fn consume(ctx: &egui::Context, ctl: &mut PaletteController) -> Command {
    let table: [(Modifiers, Key, PKey, Mods); 15] = [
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
        (Modifiers::NONE, Key::Escape, PKey::Escape, Mods::NONE),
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

pub fn draw(
    ctx: &egui::Context,
    ctl: &mut PaletteController,
    motion: &mut Motion,
    requery: &mut bool,
    hide: &mut bool,
) {
    let now = std::time::Instant::now();
    let prev_selected = ctl.state.selected;
    let cmd = consume(ctx, ctl);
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
                ctl.state.notice = Some(e.to_string());
            }
        }
        verb => {
            let mut runner = super::runner();
            match ctl.perform(verb, &mut runner) {
                Ok(()) if verb != Command::TogglePin => *hide = true,
                Ok(()) => {}
                Err(e) => ctl.state.notice = Some(e.to_string()),
            }
        }
    }

    let frame = egui::Frame::new()
        .fill(c(theme::active().ground))
        .stroke(Stroke::new(1.0_f32, c(theme::active().line_strong)))
        .inner_margin(12.0);
    egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
        if let Some(n) = ctl.state.notice.clone() {
            ui.colored_label(c(theme::active().lining), n);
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
            resp.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, true, "Search")
            });
            ui.memory_mut(|m| m.request_focus(id));
            if resp.changed() {
                ctl.state.on_input_edited();
                run_search = true;
            }
        });
        if run_search {
            if let Err(e) = ctl.search() {
                ctl.state.notice = Some(e.to_string());
            }
            // A new result list is a new page: the selection appears on it, it does not travel.
            motion.snap(ctl.state.selected);
        }
        motion.select(ctl.state.selected, now);
        ui.add_space(6.0);

        let footer_h = if ctl.state.available_update.is_some() {
            46.0
        } else {
            22.0
        };
        let list_h = (ui.available_height() - footer_h).max(60.0);
        let plan = query_lang::parse(&ctl.state.input);
        let mut clicked: Option<(usize, bool)> = None;
        egui::ScrollArea::vertical()
            .max_height(list_h)
            .auto_shrink(false)
            .show(ui, |ui| {
                if let Some(t) = ctl.state.empty_text() {
                    ui.colored_label(c(theme::active().muted), t);
                }
                if !ctl.state.results.is_empty() {
                    let origin = ui.cursor().min;
                    let y = origin.y + motion.selection(now) * ROW_HEIGHT;
                    let row_rect = egui::Rect::from_min_size(
                        egui::pos2(origin.x, y),
                        Vec2::new(ui.available_width(), ROW_HEIGHT),
                    );
                    paint_selection(ui, row_rect, motion.entrance(now));
                }
                for (i, row) in ctl.state.results.iter().enumerate() {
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
                    Err(e) => ctl.state.notice = Some(e.to_string()),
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
                ctx.accesskit_node_builder(r.id, |b| b.set_live(egui::accesskit::Live::Polite));
            });
        });
        if ctl.state.available_update.is_some() {
            ui.horizontal(|ui| draw_update_footer(ui, ctl));
        }
    });
    paint_entrance_edge(ctx, motion.entrance(now));
    if motion.running(now) {
        ctx.request_repaint();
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
    if update_button(ui, action, theme.accent).clicked() {
        ctl.start_one_click_update();
        ui.ctx().request_repaint();
    }
    ui.hyperlink_to(
        egui::RichText::new("Notes").small(),
        avail.release_url.as_str(),
    );
    if update_button(ui, "x", theme.muted)
        .on_hover_text("Dismiss update")
        .clicked()
    {
        if let Err(err) = ctl.dismiss_available_update() {
            ctl.state.notice = Some(err.to_string());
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

fn update_button(ui: &mut egui::Ui, label: impl Into<String>, color: Rgb) -> egui::Response {
    let theme = theme::active();
    ui.add(
        egui::Button::new(egui::RichText::new(label).color(c(color)))
            .small()
            .fill(c(theme.panel_2))
            .stroke(Stroke::new(1.0_f32, c(theme.line))),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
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
    let _ = scope::EXPLORER_CLASS;
}

use egui::Align2;
