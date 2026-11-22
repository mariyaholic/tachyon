//! The palette window (Windows only, baseline D3): an eframe app that starts hidden, shows on the
//! global hotkey or a second launch, and paints from `theme.rs` only.
//!
//! Everything in this module needs a Windows run to verify; Linux builds only type-check it.

mod hotkey_thread;
mod ui;

use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};

use eframe::egui;

use tachyon_core::config::ConfigCache;
use tachyon_core::exit::{Error, Result};
use tachyon_core::paths::Paths;
use tachyon_core::programs::ProgramEnv;

use crate::focus::{acquire_focus, WinFocus};
use crate::palette::{PaletteController, RealRunner};

pub const WINDOW_TITLE: &str = "Tachyon palette";

/// Messages from the hotkey and second-launch threads to the UI thread.
#[derive(Debug)]
pub enum UiMsg {
    /// Show the palette. `scope` is the Explorer folder captured before focus moved (F22).
    Show { scope: Option<String> },
    /// The hotkey could not be registered.
    HotkeyConflict(String),
}

pub struct PaletteApp {
    ctl: PaletteController,
    rx: Receiver<UiMsg>,
    visible: bool,
    shown_at: Option<std::time::Instant>,
    pending_focus: bool,
    pending_place: bool,
    requery: bool,
    hotkey_label: String,
    rebind: Arc<Mutex<Option<crate::hotkey::HotkeyBinding>>>,
    hotkey_thread: u32,
    hide_requested: bool,
    motion: crate::motion::Motion,
    os_transitions_off: bool,
}

pub fn run(paths: Paths, config: ConfigCache, background: bool) -> Result<()> {
    crate::shell::init_com();
    let Some(_instance) = hotkey_thread::single_instance()? else {
        // Another palette runs: it was told to show itself.
        return Ok(());
    };
    apply_autostart_setting(&config);

    let binding = crate::hotkey::parse(&config.config.hotkey).unwrap_or_default();
    let (tx, rx) = channel();
    let rebind = Arc::new(Mutex::new(None));
    let viewport = egui::ViewportBuilder::default()
        .with_title(WINDOW_TITLE)
        .with_inner_size([
            crate::placement::LOGICAL_WIDTH,
            crate::placement::LOGICAL_HEIGHT,
        ])
        .with_decorations(false)
        .with_always_on_top()
        .with_taskbar(false)
        .with_visible(!background);
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    let label = binding.label.clone();
    let rebind2 = Arc::clone(&rebind);
    eframe::run_native(
        WINDOW_TITLE,
        options,
        Box::new(move |cc| {
            ui::install_style(
                &cc.egui_ctx,
                config.config.theme_family,
                config.config.theme,
            );
            let hotkey_thread =
                hotkey_thread::spawn(binding, tx, Arc::clone(&rebind2), cc.egui_ctx.clone());
            let mut ctl = PaletteController::new(paths, config, ProgramEnv::capture());
            ctl.service = tachyon_idx::service::query_service_state();
            let mut motion = crate::motion::Motion::default();
            let now = std::time::Instant::now();
            if !background {
                ctl.on_show();
                motion.on_show(ui::client_area_animation(), ctl.state.selected, now);
                maybe_spawn_update_check(&ctl);
            }
            Ok(Box::new(PaletteApp {
                ctl,
                rx,
                visible: !background,
                shown_at: (!background).then_some(now),
                motion,
                os_transitions_off: false,
                pending_focus: !background,
                pending_place: !background,
                requery: false,
                hotkey_label: label,
                rebind: rebind2,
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
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                UiMsg::Show { scope } => self.show(ctx, scope),
                UiMsg::HotkeyConflict(text) => {
                    // `show` runs `on_show`, which clears the notice: set it afterwards.
                    if !self.visible {
                        self.show(ctx, None);
                    }
                    self.ctl.state.notice = Some(text);
                }
            }
        }
        if !self.os_transitions_off {
            // The window exists hidden from start-up, so this lands before the first show.
            if let Some(hwnd) = ui::find_window() {
                ui::disable_os_transitions(hwnd);
                self.os_transitions_off = true;
            }
        }
        if !self.visible {
            return;
        }
        if self.pending_place {
            self.pending_place = false;
            ui::place_window();
        }
        if self.pending_focus {
            self.pending_focus = false;
            if let Some(hwnd) = ui::find_window() {
                acquire_focus(&mut WinFocus, hwnd);
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        // A stale answer stays on screen; when the indexer catches up, the same query runs again
        // in place. The check is a one-row read once a second, and only while visible.
        self.ctl.poll_refresh();
        if self.ctl.refresh_pending() {
            ctx.request_repaint_after(crate::palette::REFRESH_CHECK);
        }
        ui::draw(
            ctx,
            &mut self.ctl,
            &mut self.motion,
            &mut self.requery,
            &mut self.hide_requested,
        );

        let lost_focus = ctx.input(|i| i.viewport().focused == Some(false));
        let settled = !self.pending_focus
            && self
                .shown_at
                .is_some_and(|t| t.elapsed() > std::time::Duration::from_millis(400));
        if self.hide_requested || (lost_focus && settled) {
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
    fn show(&mut self, ctx: &egui::Context, scope: Option<String>) {
        // The service may have started or stopped since the palette launched.
        self.ctl.service = tachyon_idx::service::query_service_state();
        self.ctl.on_show();
        // Settings reload on show (D5), and the system theme may have flipped since.
        let cfg = &self.ctl.config.config;
        ui::install_style(ctx, cfg.theme_family, cfg.theme);
        maybe_spawn_update_check(&self.ctl);
        self.ctl.set_scope(scope);
        // Settings may have changed the hotkey: tell the hotkey thread to rebind.
        if let Ok(b) = crate::hotkey::parse(&self.ctl.config.config.hotkey) {
            if b.label != self.hotkey_label {
                self.hotkey_label = b.label.clone();
                *self.rebind.lock().unwrap_or_else(|e| e.into_inner()) = Some(b);
                hotkey_thread::wake(self.hotkey_thread);
            }
        }
        self.visible = true;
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
