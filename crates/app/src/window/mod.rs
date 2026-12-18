//! The palette window (Windows only, baseline D3): an eframe app that starts hidden, shows on the
//! global hotkey or a second launch, and paints from `theme.rs` only.
//!
//! Windows-only platform code.

mod hotkey_thread;
mod ui;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui;

use tachyon_core::config::ConfigCache;
use tachyon_core::exit::{Error, Result};
use tachyon_core::paths::Paths;
use tachyon_core::programs::ProgramEnv;
use tachyon_core::update::UpdateInstallPhase;

use crate::focus::{acquire_focus, WinFocus};
use crate::hotkey::HotkeyBinding;
use crate::integration::LaunchHandoff;
use crate::palette::{ActiveTab, PaletteController, RealRunner, NOTICE_DURATION};

pub const WINDOW_TITLE: &str = "Tachyon";

/// Actions sent to the palette window.
#[derive(Debug)]
pub enum UiMsg {
    /// Show the palette. `scope` is the Explorer folder captured before focus moved (F22) or
    /// passed via `--in` / `--uri`, and `query` is an optional initial query from `--uri`.
    Show {
        scope: Option<String>,
        query: Option<String>,
    },
    Toggle(Option<String>),
    OpenSettings,
    ReindexNow,
    CheckUpdates,
    ToggleMaximized,
    SetWindowSize {
        width: u32,
        height: u32,
        maximized: bool,
    },
    Quit,
    Rebind(HotkeyBinding),
    /// The hotkey could not be registered.
    HotkeyConflict {
        message: String,
        rollback: Option<(u64, String)>,
    },
}

struct HotkeyRebind {
    generation: u64,
    binding: HotkeyBinding,
}

pub struct PaletteApp {
    ctl: PaletteController,
    rx: Receiver<UiMsg>,
    visible: bool,
    shown_at: Option<std::time::Instant>,
    has_focused: bool,
    pending_focus: bool,
    pending_place: bool,
    maximized: bool,
    logo_texture: Option<egui::TextureHandle>,
    requery: bool,
    hotkey_label: String,
    rebind: Arc<Mutex<Option<HotkeyRebind>>>,
    rebind_generation: u64,
    intercept_win_search: Arc<AtomicBool>,
    last_intercept_win_search: bool,
    hotkey_thread: hotkey_thread::HotkeyThread,
    hide_requested: bool,
    motion: crate::motion::Motion,
    os_transitions_off: bool,
}

pub fn run(
    paths: Paths,
    config: ConfigCache,
    background: bool,
    handoff: LaunchHandoff,
) -> Result<()> {
    crate::shell::init_com();
    let Some(mut instance) = hotkey_thread::single_instance(&paths.home, &handoff)? else {
        // Another palette runs: it was told to show itself.
        return Ok(());
    };
    let _ = std::fs::remove_file(crate::integration::handoff_path(&paths.home));
    let show_event = instance.take_show_event();
    apply_autostart_setting(&config);

    let binding = crate::hotkey::parse(&config.config.hotkey).unwrap_or_default();
    let (tx, rx) = channel();
    let rebind = Arc::new(Mutex::new(None));
    let initial_intercept = config.config.intercept_win_search;
    let intercept_win_search = Arc::new(AtomicBool::new(initial_intercept));
    let viewport = egui::ViewportBuilder::default()
        .with_title(WINDOW_TITLE)
        .with_icon(crate::icon::viewport_icon())
        .with_inner_size([
            config.config.window_width as f32,
            config.config.window_height as f32,
        ])
        .with_min_inner_size([560.0, 400.0])
        .with_resizable(true)
        .with_maximized(config.config.window_maximized)
        .with_decorations(false)
        .with_taskbar(true)
        .with_visible(!background);
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    let label = binding.label.clone();
    let rebind2 = Arc::clone(&rebind);
    let intercept2 = Arc::clone(&intercept_win_search);
    eframe::run_native(
        WINDOW_TITLE,
        options,
        Box::new(move |cc| {
            ui::register_window_thread();
            ui::install_style(
                &cc.egui_ctx,
                config.config.theme_family,
                config.config.theme,
            );
            let hotkey_thread = hotkey_thread::spawn(
                paths.home.clone(),
                show_event,
                binding,
                Arc::clone(&intercept2),
                tx,
                Arc::clone(&rebind2),
                cc.egui_ctx.clone(),
            );
            let mut ctl = PaletteController::new(paths, config, ProgramEnv::capture());
            ctl.service = tachyon_idx::service::query_service_state();
            let mut motion = crate::motion::Motion::default();
            let mut requery = false;
            let shown_at = if background {
                None
            } else {
                ctl.on_show();
                if handoff.scope.is_some() {
                    ctl.set_scope(handoff.scope);
                }
                if let Some(q) = handoff.query {
                    ctl.state.input = q;
                    requery = true;
                }
                maybe_spawn_update_check(&ctl);
                let now = std::time::Instant::now();
                motion.on_show(ui::client_area_animation(), ctl.state.selected, now);
                Some(now)
            };
            Ok(Box::new(PaletteApp {
                maximized: ctl.config.config.window_maximized,
                logo_texture: None,
                ctl,
                rx,
                visible: !background,
                shown_at,
                has_focused: false,
                motion,
                os_transitions_off: false,
                pending_focus: !background,
                pending_place: !background,
                requery,
                hotkey_label: label,
                rebind: rebind2,
                rebind_generation: 0,
                intercept_win_search: intercept2,
                last_intercept_win_search: initial_intercept,
                hotkey_thread,
                hide_requested: false,
            }))
        }),
    )
    .map_err(|e| Error::Io {
        context: "run palette window",
        source: std::io::Error::other(e.to_string()),
    })
}

fn apply_autostart_setting(config: &ConfigCache) {
    use crate::autostart::{apply, AutostartAction, RegistryStore, RunStore};
    let mut store = RegistryStore;
    let enabled = store.get().ok().flatten().is_some();
    if enabled != config.config.autostart {
        let exe = std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let action = if config.config.autostart {
            AutostartAction::Enable
        } else {
            AutostartAction::Disable
        };
        let _ = apply(&mut store, action, &exe);
    }
}

impl eframe::App for PaletteApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if ctx.input(|i| i.viewport().close_requested()) {
            self.quit(ctx);
            return;
        }
        self.maximized = ctx
            .input(|i| i.viewport().maximized)
            .unwrap_or(self.maximized);
        while let Ok(msg) = self.rx.try_recv() {
            if self.handle_message(ctx, msg) {
                return;
            }
        }
        if !self.os_transitions_off {
            // The window exists hidden from start-up, so this lands before the first show.
            if let Some(hwnd) = ui::find_window() {
                ui::apply_large_window_icon(hwnd);
                ui::disable_os_transitions(hwnd);
                self.os_transitions_off = true;
                if !self.visible {
                    // eframe shows the native window after rendering its first frame.
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                }
            }
        }
        let index_before = self.ctl.index_job_state();
        self.requery |= self.ctl.poll_indexer();
        // The Start Menu walk runs off the UI thread; its list arrives here.
        self.requery |= self.ctl.poll_programs();
        if !self.visible {
            if self.ctl.index_poll_pending() || self.ctl.programs_pending() {
                ctx.request_repaint_after(Duration::from_millis(500));
            }
            return;
        }
        if self.pending_place {
            self.pending_place = false;
            let config = &self.ctl.config.config;
            ui::place_window(self.maximized, config.window_width, config.window_height);
        }
        if self.pending_focus {
            self.pending_focus = false;
            if let Some(hwnd) = ui::find_window() {
                acquire_focus(&mut WinFocus, hwnd);
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            self.shown_at = Some(std::time::Instant::now());
        }
        // A stale answer stays on screen; when the indexer catches up, the same query runs again
        // in place. The check is a one-row read once a second, and only while visible.
        self.ctl.poll_refresh();
        if self.ctl.refresh_pending() {
            ctx.request_repaint_after(crate::palette::REFRESH_CHECK);
        }
        self.ctl.poll_manual_update();
        self.ctl.state.expire_notice_if_due();
        let notice_before = self.ctl.state.notice_set_at;
        if matches!(
            self.ctl.update_install_phase(),
            UpdateInstallPhase::Downloading
                | UpdateInstallPhase::Verifying
                | UpdateInstallPhase::Installing
        ) {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        let cfg = &self.ctl.config.config;
        let (family, setting, policy) = (cfg.theme_family, cfg.theme, cfg.update_check);
        if ctx.input_mut(|i| {
            let pressed = i.events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::Key {
                        key: egui::Key::F11,
                        pressed: true,
                        repeat: false,
                        ..
                    }
                )
            });
            pressed && i.consume_key(egui::Modifiers::NONE, egui::Key::F11)
        }) {
            self.toggle_maximized(ctx);
        }
        let logo = self.logo_texture.get_or_insert_with(|| {
            ctx.load_texture(
                "tachyon-logo",
                crate::icon::color_image(),
                egui::TextureOptions::LINEAR,
            )
        });
        let action = ui::draw(
            ctx,
            &mut self.ctl,
            &mut self.motion,
            &mut self.requery,
            &mut self.hide_requested,
            self.maximized,
            logo,
        );
        if action.is_some_and(|msg| self.handle_message(ctx, msg)) {
            return;
        }
        let cfg = &self.ctl.config.config;
        if (cfg.theme_family, cfg.theme) != (family, setting) {
            ui::apply_theme(ctx, cfg.theme_family, cfg.theme);
        }
        if cfg.update_check != policy {
            maybe_spawn_update_check(&self.ctl);
        }
        if self.sync_win_search_hook() {
            hotkey_thread::wake(self.hotkey_thread.id);
        }
        let notice = &self.ctl.state;
        if notice.notice_set_at != notice_before {
            ctx.request_repaint();
        }
        if let Some(set_at) = notice.notice_set_at.filter(|_| !notice.notice_is_error) {
            ctx.request_repaint_after(NOTICE_DURATION.saturating_sub(set_at.elapsed()));
        }
        let index_now = self.ctl.index_job_state();
        if index_now != index_before {
            ctx.request_repaint();
        }
        if self.ctl.programs_pending() {
            ctx.request_repaint_after(Duration::from_millis(50));
        } else if self.ctl.index_poll_pending() || self.ctl.manual_update_pending() {
            ctx.request_repaint_after(Duration::from_millis(500));
        }

        let focused = ctx.input(|i| i.viewport().focused);
        if focused == Some(true) {
            self.has_focused = true;
        }
        let settled = !self.pending_focus
            && self
                .shown_at
                .is_some_and(|t| t.elapsed() > std::time::Duration::from_millis(400));
        if self.hide_requested
            || (self.ctl.config.config.hide_on_blur
                && focused == Some(false)
                && self.has_focused
                && settled)
        {
            self.hide(ctx);
        }
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        let c = crate::theme::active().ground;
        [
            f32::from(c.0) / 255.0,
            f32::from(c.1) / 255.0,
            f32::from(c.2) / 255.0,
            1.0,
        ]
    }
}

impl PaletteApp {
    fn handle_message(&mut self, ctx: &egui::Context, message: UiMsg) -> bool {
        if matches!(
            message,
            UiMsg::OpenSettings | UiMsg::CheckUpdates | UiMsg::ReindexNow
        ) {
            if !self.visible {
                self.show(ctx, None, None);
            }
            self.pending_focus = true;
        }
        match message {
            UiMsg::Show { scope, query } => self.show(ctx, scope, query),
            UiMsg::Toggle(scope) => {
                if self.visible {
                    self.hide(ctx);
                } else {
                    self.show(ctx, scope, None);
                }
            }
            UiMsg::OpenSettings => ui::set_active_tab(ctx, &mut self.ctl, ActiveTab::Settings),
            UiMsg::CheckUpdates => {
                ui::set_active_tab(ctx, &mut self.ctl, ActiveTab::Settings);
                self.ctl.trigger_manual_update_check();
            }
            UiMsg::ReindexNow => self.ctl.start_indexing(),
            UiMsg::ToggleMaximized => self.toggle_maximized(ctx),
            UiMsg::SetWindowSize {
                width,
                height,
                maximized,
            } => match self.ctl.set_window_size(width, height, maximized) {
                Ok(()) => {
                    self.set_maximized(ctx, maximized);
                    if !maximized {
                        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                            width as f32,
                            height as f32,
                        )));
                    }
                }
                Err(error) => self.ctl.state.set_notice(error.to_string(), true),
            },
            UiMsg::Quit => {
                self.quit(ctx);
                return true;
            }
            UiMsg::Rebind(binding) => {
                self.queue_rebind(binding);
                hotkey_thread::wake(self.hotkey_thread.id);
            }
            UiMsg::HotkeyConflict { message, rollback } => {
                if !self.visible {
                    self.show(ctx, None, None);
                }
                let mut notice = message;
                if let Some((generation, previous)) = rollback {
                    // Showing the palette may have loaded a newer hotkey from the config file.
                    if generation != self.rebind_generation {
                        return false;
                    }
                    if let Err(error) = self.restore_hotkey(previous) {
                        notice.push_str(&format!(" Could not restore the saved hotkey. {error}"));
                    }
                }
                self.ctl.state.set_notice(notice, true);
            }
        }
        false
    }

    fn toggle_maximized(&mut self, ctx: &egui::Context) {
        self.set_maximized(ctx, !self.maximized);
    }

    fn set_maximized(&mut self, ctx: &egui::Context, maximized: bool) {
        self.maximized = maximized;
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(maximized));
    }

    fn quit(&mut self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        self.hotkey_thread.stop();
        // Let an already queued rollback reach disk even if quit arrived before its notice.
        while let Ok(message) = self.rx.try_recv() {
            let UiMsg::HotkeyConflict {
                rollback: Some((generation, previous)),
                ..
            } = message
            else {
                continue;
            };
            if generation == self.rebind_generation {
                if let Err(error) = self.restore_hotkey(previous) {
                    eprintln!("tachyon: could not restore the saved hotkey. {error}");
                }
            }
        }
    }

    fn restore_hotkey(&mut self, previous: String) -> Result<()> {
        self.hotkey_label.clone_from(&previous);
        self.ctl.restore_hotkey(previous)
    }

    fn show(&mut self, ctx: &egui::Context, scope: Option<String>, query: Option<String>) {
        // The service may have started or stopped since the palette launched.
        self.ctl.service = tachyon_idx::service::query_service_state();
        self.ctl.on_show();
        // Settings reload on show (D5), and the system theme may have flipped since.
        let cfg = &self.ctl.config.config;
        ui::apply_theme(ctx, cfg.theme_family, cfg.theme);
        maybe_spawn_update_check(&self.ctl);
        ui::set_active_tab(ctx, &mut self.ctl, ActiveTab::Search);
        self.ctl.set_scope(scope);
        if let Some(q) = query {
            self.ctl.state.input = q;
            self.requery = true;
        }
        // Settings may have changed the hotkey or Win+S hook: tell the hotkey thread to update.
        let mut wake_hotkey = false;
        if let Ok(b) = crate::hotkey::parse(&self.ctl.config.config.hotkey) {
            if b.label != self.hotkey_label {
                self.queue_rebind(b);
                wake_hotkey = true;
            }
        }
        wake_hotkey |= self.sync_win_search_hook();
        if wake_hotkey {
            hotkey_thread::wake(self.hotkey_thread.id);
        }
        self.visible = true;
        self.has_focused = false;
        self.hide_requested = false;
        self.pending_place = true;
        self.pending_focus = true;
        let now = std::time::Instant::now();
        self.shown_at = Some(now);
        self.motion
            .on_show(ui::client_area_animation(), self.ctl.state.selected, now);
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.request_repaint();
    }

    fn queue_rebind(&mut self, binding: HotkeyBinding) {
        self.hotkey_label.clone_from(&binding.label);
        self.rebind_generation += 1;
        *self.rebind.lock().unwrap_or_else(|e| e.into_inner()) = Some(HotkeyRebind {
            generation: self.rebind_generation,
            binding,
        });
    }

    fn sync_win_search_hook(&mut self) -> bool {
        let enabled = self.ctl.config.config.intercept_win_search;
        if enabled == self.last_intercept_win_search {
            return false;
        }
        self.last_intercept_win_search = enabled;
        self.intercept_win_search.store(enabled, Ordering::Release);
        true
    }

    fn hide(&mut self, ctx: &egui::Context) {
        self.visible = false;
        self.hide_requested = false;
        ui::reset_drag_started();
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
    }
}

fn maybe_spawn_update_check(ctl: &PaletteController) {
    let cfg = &ctl.config.config;
    if cfg.update_check == tachyon_core::update::UpdateCheckMode::Off {
        return;
    }
    let Some(ledger) = ctl.ledger.as_ref() else {
        return;
    };
    let st = ledger.read_update_state().unwrap_or_default();
    crate::update_check::spawn_if_due(&ctl.paths.ui_db, cfg, &st);
}

pub(crate) fn runner() -> RealRunner {
    RealRunner
}
