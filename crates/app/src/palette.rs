//! Palette model (F13, F15, F18, F22, F27) and the controller that wires it to the index, the
//! ui ledger and the verbs. Everything here is pure or testable without a window.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use rusqlite::Connection;

use tachyon_core::access::{platform_filter, AccessCache, PlatformProbe};
use tachyon_core::config::{
    set_key_in_text, write_bool_key, write_disk_policy, write_string_key, Config, ConfigCache,
    ThemeFamily, ThemeSetting,
};
use tachyon_core::db::{get_meta, list_volumes, open_readonly};
use tachyon_core::disks::{effective_decision, next_disk_to_prompt, DiskDecision, DiskInfo};
use tachyon_core::exit::{Error, Result};
use tachyon_core::fold;
use tachyon_core::paths::Paths;
use tachyon_core::programs::{load_programs, roots as program_roots, ProgramEnv, ProgramRoot};
use tachyon_core::query::{
    query_with, MatchKind, QueryContext, QueryFilter, QueryResponse, QueryResultRow,
};
use tachyon_core::refresh::{self, index_mark, IndexMark};
use tachyon_core::ui_db::{query_key, UiLedger, LAUNCH_CANDIDATES};
use tachyon_core::update::{AvailableUpdate, UpdateCheckMode, UpdateInstallPhase};
use tachyon_idx::service::ServiceState;

use crate::actions::{execute_verb, Verb};
use crate::hotkey::HotkeyBinding;
use crate::indexer::{discover_fixed_disks, IndexJobState, IndexManager};
use crate::update_check::UpdateCheckOutcome;

/// Rows from the end of the loaded page at which the next page is requested.
pub const LOAD_MORE_MARGIN: usize = 5;
pub const NOTICE_DURATION: Duration = Duration::from_secs(6);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Enter,
    Up,
    Down,
    PageUp,
    PageDown,
    Backspace,
    Escape,
    Char(char),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

impl Mods {
    pub const NONE: Mods = Mods {
        ctrl: false,
        shift: false,
        alt: false,
    };
    pub const CTRL: Mods = Mods {
        ctrl: true,
        shift: false,
        alt: false,
    };
    pub const SHIFT: Mods = Mods {
        ctrl: false,
        shift: true,
        alt: false,
    };
    pub const CTRL_SHIFT: Mods = Mods {
        ctrl: true,
        shift: true,
        alt: false,
    };
}

/// What the UI must do after a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    None,
    Open,
    Reveal,
    RunAsAdmin,
    OpenWith,
    CopyPath,
    CopyFile,
    TogglePin,
    /// History moved: the input text changed, run the query again.
    Requery,
    LoadMore,
    ClearScope,
    Hide,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexerState {
    Live,
    CatchingUp { volumes: usize },
    WalkOnly,
    Stale { reason: String },
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexerStatus {
    pub state: IndexerState,
    pub offline: usize,
}

impl IndexerStatus {
    pub fn line(&self) -> String {
        let base = match &self.state {
            IndexerState::Live => "Index is live".to_string(),
            IndexerState::CatchingUp { volumes } => {
                format!("Catching up on {volumes} volume{}", plural(*volumes))
            }
            IndexerState::WalkOnly => "Walk mode only, no live updates".to_string(),
            IndexerState::Stale { reason } => format!("Index may be behind: {reason}"),
            IndexerState::Stopped => "Indexer service is stopped".to_string(),
        };
        if self.offline > 0 {
            format!(
                "{base}; {} drive{} offline",
                self.offline,
                plural(self.offline)
            )
        } else {
            base
        }
    }

    pub fn is_live(&self) -> bool {
        self.state == IndexerState::Live
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

/// Derives the status from `tachyon_volumes`, the `volume.<id>.*` meta keys and the service
/// state.
pub fn derive_status(conn: &Connection, service: ServiceState) -> Result<IndexerStatus> {
    let vols = list_volumes(conn)?;
    let mut offline = 0;
    let mut catching = 0;
    let mut error: Option<String> = None;
    let mut stale: Option<String> = None;
    for v in &vols {
        let off = get_meta(conn, &format!("volume.{}.offline", v.id))?.as_deref() == Some("1");
        if off {
            offline += 1;
            continue;
        }
        let phase = get_meta(conn, &format!("volume.{}.phase", v.id))?;
        match v.state.as_str() {
            "error" => error = error.or(Some(format!("indexing error on {}", v.mount))),
            "stale" => stale = stale.or(Some(format!("{} is stale", v.mount))),
            "indexing" => catching += 1,
            _ if matches!(phase.as_deref(), Some("initial" | "catchup")) => catching += 1,
            _ => {}
        }
    }
    let active: Vec<_> = vols.iter().collect();
    let has_usn = active.iter().any(|v| v.mode == "usn");
    let state = if vols.is_empty() {
        IndexerState::Stale {
            reason: "nothing is indexed yet".to_string(),
        }
    } else if has_usn && service == ServiceState::Stopped {
        IndexerState::Stopped
    } else if let Some(reason) = error.or(stale) {
        IndexerState::Stale { reason }
    } else if has_usn && service == ServiceState::NotInstalled {
        IndexerState::Stale {
            reason: "the indexer service is not installed".to_string(),
        }
    } else if catching > 0 {
        IndexerState::CatchingUp { volumes: catching }
    } else if !has_usn {
        IndexerState::WalkOnly
    } else {
        IndexerState::Live
    };
    Ok(IndexerStatus { state, offline })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub folder: String,
    pub label: String,
}

#[derive(Debug)]
pub struct PaletteState {
    pub input: String,
    pub scope: Option<Scope>,
    pub results: Vec<QueryResultRow>,
    pub selected: usize,
    pub stale: bool,
    pub more: bool,
    pub total_hint: Option<usize>,
    pub sizes_partial: bool,
    pub pinned: HashSet<String>,
    pub history: Vec<String>,
    history_cursor: Option<usize>,
    pub status: IndexerStatus,
    pub notice: Option<String>,
    pub notice_set_at: Option<Instant>,
    pub notice_is_error: bool,
    pub available_update: Option<AvailableUpdate>,
    pub active_tab: ActiveTab,
    pub disks: Vec<DiskInfo>,
    pub hotkey_draft: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActiveTab {
    #[default]
    Search,
    Disks,
    Settings,
}

impl Default for PaletteState {
    fn default() -> Self {
        Self {
            input: String::new(),
            scope: None,
            results: Vec::new(),
            selected: 0,
            stale: false,
            more: false,
            total_hint: None,
            sizes_partial: false,
            pinned: HashSet::new(),
            history: Vec::new(),
            history_cursor: None,
            status: IndexerStatus {
                state: IndexerState::Live,
                offline: 0,
            },
            notice: None,
            notice_set_at: None,
            notice_is_error: false,
            available_update: None,
            active_tab: ActiveTab::Search,
            disks: Vec::new(),
            hotkey_draft: String::new(),
        }
    }
}

impl PaletteState {
    pub fn set_notice(&mut self, msg: impl Into<String>, is_error: bool) {
        self.notice = Some(msg.into());
        self.notice_set_at = Some(Instant::now());
        self.notice_is_error = is_error;
    }

    pub fn clear_notice(&mut self) {
        self.notice = None;
        self.notice_set_at = None;
        self.notice_is_error = false;
    }

    pub fn expire_notice_if_due(&mut self) -> bool {
        if !self.notice_is_error
            && self
                .notice_set_at
                .is_some_and(|set_at| set_at.elapsed() >= NOTICE_DURATION)
        {
            self.clear_notice();
            return true;
        }
        false
    }

    pub fn selected_result(&self) -> Option<&QueryResultRow> {
        self.results.get(self.selected)
    }

    /// Replaces (or with `append`, extends) the result list.
    pub fn apply_response(&mut self, resp: QueryResponse, append: bool) {
        self.stale = resp.stale;
        self.more = resp.more;
        self.total_hint = resp.total_hint;
        self.sizes_partial = resp.sizes_partial;
        if append {
            self.results.extend(resp.results);
        } else {
            self.results = resp.results;
            self.selected = 0;
        }
    }

    /// "12 results", "50+ results", "No results". The UI announces this after each query (F23).
    pub fn count_text(&self) -> String {
        let n = self.results.len();
        if n == 0 {
            return "No results".to_string();
        }
        match (self.total_hint, self.more) {
            (Some(t), _) => format!("{t} result{}", plural(t)),
            (None, true) => format!("{n}+ results"),
            (None, false) => format!("{n} result{}", plural(n)),
        }
    }

    pub fn status_line(&self) -> String {
        self.status.line()
    }

    /// Text for an empty result list: says so when the index may be behind.
    pub fn empty_text(&self) -> Option<String> {
        if !self.results.is_empty() || self.input.trim().is_empty() {
            return None;
        }
        Some(if self.status.is_live() {
            "No matches".to_string()
        } else if matches!(self.status.state, IndexerState::Stale { .. }) {
            // That status line already starts "Index may be behind: ...".
            format!("No matches. {}", self.status.line())
        } else {
            format!(
                "No matches. The index may be behind: {}",
                self.status.line()
            )
        })
    }

    pub fn is_pinned(&self, row: &QueryResultRow) -> bool {
        self.pinned.contains(&fold::path_key(&row.path))
    }

    /// Pure key handling. Selection and history movement apply here; the returned command is what
    /// the caller still has to perform.
    pub fn handle_key(&mut self, key: Key, mods: Mods) -> Command {
        match (key, mods) {
            (Key::Escape, _) => Command::Hide,
            (Key::Enter, m) if m.ctrl => Command::Reveal,
            (Key::Enter, m) if m.shift => Command::RunAsAdmin,
            (Key::Enter, _) => Command::Open,
            (Key::Char(c), m) if m.ctrl && m.shift && c.eq_ignore_ascii_case(&'c') => {
                Command::CopyFile
            }
            (Key::Char(c), m) if m.ctrl && c.eq_ignore_ascii_case(&'c') => Command::CopyPath,
            (Key::Char(c), m) if m.ctrl && c.eq_ignore_ascii_case(&'o') => Command::OpenWith,
            (Key::Char(c), m) if m.ctrl && c.eq_ignore_ascii_case(&'p') => Command::TogglePin,
            (Key::Backspace, _) if self.input.is_empty() && self.scope.is_some() => {
                Command::ClearScope
            }
            (Key::Up, _) if self.input.is_empty() || self.selected == 0 => self.history_prev(),
            (Key::Up, _) => {
                self.selected -= 1;
                Command::None
            }
            (Key::PageUp, _) => {
                self.selected = self.selected.saturating_sub(8);
                Command::None
            }
            (Key::Down, _) | (Key::PageDown, _) => {
                if self.history_cursor.is_some() && self.results.is_empty() {
                    return self.history_next();
                }
                let step = if key == Key::PageDown { 8 } else { 1 };
                let last = self.results.len().saturating_sub(1);
                self.selected = (self.selected + step).min(last);
                if self.more && self.selected + LOAD_MORE_MARGIN >= self.results.len() {
                    Command::LoadMore
                } else {
                    Command::None
                }
            }
            _ => Command::None,
        }
    }

    fn history_prev(&mut self) -> Command {
        if self.history.is_empty() {
            return Command::None;
        }
        let next = match self.history_cursor {
            None => 0,
            Some(i) => (i + 1).min(self.history.len() - 1),
        };
        self.history_cursor = Some(next);
        self.input = self.history[next].clone();
        Command::Requery
    }

    fn history_next(&mut self) -> Command {
        match self.history_cursor {
            Some(0) | None => {
                self.history_cursor = None;
                self.input.clear();
            }
            Some(i) => {
                self.history_cursor = Some(i - 1);
                self.input = self.history[i - 1].clone();
            }
        }
        Command::Requery
    }

    /// Clears what belongs to the previous showing: text, results, paging flags and the history
    /// position, so the first Up of a new showing starts at the newest entry. The scope chip is
    /// set separately by the caller, and the notice by `on_show`.
    pub fn reset_for_show(&mut self) {
        self.input.clear();
        self.results.clear();
        self.selected = 0;
        self.more = false;
        self.total_hint = None;
        self.history_cursor = None;
    }

    /// Typing leaves history navigation.
    pub fn on_input_edited(&mut self) {
        self.history_cursor = None;
    }
}

/// Runs verbs. Tests substitute a recorder.
pub trait VerbRunner {
    fn run(&mut self, verb: Verb, path: &Path) -> Result<()>;
}

pub struct RealRunner;

impl VerbRunner for RealRunner {
    fn run(&mut self, verb: Verb, path: &Path) -> Result<()> {
        execute_verb(verb, path)
    }
}

/// Owns the connections and caches behind one palette window.
pub struct PaletteController {
    pub paths: Paths,
    pub config: ConfigCache,
    pub state: PaletteState,
    pub ledger: Option<UiLedger>,
    pub indexer: IndexManager,
    session_later_disks: BTreeSet<String>,
    queued_disks: BTreeSet<char>,
    started_disks: BTreeSet<char>,
    last_index_disk: Option<String>,
    last_index_finished_at: Option<i64>,
    index_ready: bool,
    conn: Option<Connection>,
    open_error: Option<String>,
    access: AccessCache<PlatformProbe>,
    programs: Vec<QueryResultRow>,
    program_job: Option<mpsc::Receiver<ProgramList>>,
    program_generation: u64,
    program_reload_queued: bool,
    roots: Vec<ProgramRoot>,
    page: usize,
    pub env: ProgramEnv,
    pub service: ServiceState,
    watch: Option<RefreshWatch>,
    update_install_phase: Arc<Mutex<UpdateInstallPhase>>,
    manual_update: Option<mpsc::Receiver<Result<UpdateCheckOutcome>>>,
}

/// One finished background program walk. The generation drops a list that a later show made
/// obsolete, so the palette never paints an older Start Menu over a newer one.
struct ProgramList {
    generation: u64,
    programs: Vec<QueryResultRow>,
}

/// After a stale answer the palette asks the indexer to catch up and watches the index mark.
/// When the mark moves it runs the same query again in place (owner decision 5, 2026-11-18).
#[derive(Debug, Clone, Copy)]
struct RefreshWatch {
    mark: IndexMark,
    since: Instant,
    checked: Instant,
}

/// How often a visible palette reads the index mark while a refresh is pending.
pub const REFRESH_CHECK: Duration = Duration::from_secs(1);
/// A refresh that has not landed by then is dropped; the next stale answer starts another.
pub const REFRESH_GIVE_UP: Duration = Duration::from_secs(120);

impl PaletteController {
    pub fn new(paths: Paths, config: ConfigCache, env: ProgramEnv) -> Self {
        let ledger = UiLedger::open(&paths.ui_db).ok();
        let state = PaletteState {
            disks: discover_fixed_disks(),
            hotkey_draft: config.config.hotkey.clone(),
            ..Default::default()
        };
        Self {
            paths,
            config,
            state,
            ledger,
            indexer: IndexManager::new(),
            session_later_disks: BTreeSet::new(),
            queued_disks: BTreeSet::new(),
            started_disks: BTreeSet::new(),
            last_index_disk: None,
            last_index_finished_at: None,
            index_ready: false,
            conn: None,
            open_error: None,
            access: platform_filter(),
            programs: Vec::new(),
            program_job: None,
            program_generation: 0,
            program_reload_queued: false,
            roots: Vec::new(),
            page: 0,
            env,
            service: ServiceState::Unknown,
            watch: None,
            update_install_phase: Arc::default(),
            manual_update: None,
        }
    }

    pub fn set_theme_family(&mut self, family: ThemeFamily) -> Result<()> {
        write_string_key(&self.paths.config, "theme_family", family.name())?;
        self.config.config.theme_family = family;
        Ok(())
    }

    pub fn set_theme(&mut self, setting: ThemeSetting) -> Result<()> {
        let value = match setting {
            ThemeSetting::System => "system",
            ThemeSetting::Dark => "dark",
            ThemeSetting::Light => "light",
        };
        write_string_key(&self.paths.config, "theme", value)?;
        self.config.config.theme = setting;
        Ok(())
    }

    pub fn set_hide_on_blur(&mut self, enabled: bool) -> Result<()> {
        write_bool_key(&self.paths.config, "hide_on_blur", enabled)?;
        self.config.config.hide_on_blur = enabled;
        Ok(())
    }

    pub fn set_window_size(&mut self, width: u32, height: u32, maximized: bool) -> Result<()> {
        save_window_size(&self.paths.config, width, height, maximized)?;
        let config = &mut self.config.config;
        config.window_width = width;
        config.window_height = height;
        config.window_maximized = maximized;
        Ok(())
    }

    pub fn pending_disk_prompt(&self) -> Option<DiskInfo> {
        let config = &self.config.config;
        next_disk_to_prompt(
            &self.state.disks,
            &config.disk_policies,
            &self.session_later_disks,
            config.auto_index_new_disks,
        )
    }

    pub fn disk_decision(&self, disk: &DiskInfo) -> Option<DiskDecision> {
        effective_decision(
            disk,
            &self.config.config.disk_policies,
            &self.session_later_disks,
            self.config.config.auto_index_new_disks,
        )
    }

    pub fn decide_disk(&mut self, letter: char, decision: DiskDecision) -> Result<()> {
        self.apply_disk_decision(letter, decision, decision != DiskDecision::Later)
    }

    pub fn save_disk_decision(&mut self, letter: char, decision: DiskDecision) -> Result<()> {
        self.apply_disk_decision(letter, decision, true)
    }

    fn apply_disk_decision(
        &mut self,
        letter: char,
        decision: DiskDecision,
        persist: bool,
    ) -> Result<()> {
        let letter = letter.to_ascii_uppercase();
        let Some(disk) = self.disk(letter) else {
            return Err(Error::NotFound(format!("Drive {letter}: is unavailable.")));
        };
        let already_indexing = self.indexer.active_disk().as_deref() == Some(disk.root.as_str());
        let key = letter.to_string();
        if persist {
            write_disk_policy(&self.paths.config, letter, decision)?;
            self.session_later_disks.remove(&key);
            self.config.config.disk_policies.insert(key, decision);
        } else {
            self.session_later_disks.insert(key);
        }
        if decision == DiskDecision::Yes {
            if !already_indexing {
                self.queued_disks.insert(letter);
            }
            self.start_queued_disk();
        } else {
            self.queued_disks.remove(&letter);
        }
        Ok(())
    }

    pub fn set_auto_index_new_disks(&mut self, enabled: bool) -> Result<()> {
        write_bool_key(&self.paths.config, "auto_index_new_disks", enabled)?;
        self.config.config.auto_index_new_disks = enabled;
        self.queue_configured_disks();
        self.start_queued_disk();
        Ok(())
    }

    pub fn reindex_disk(&mut self, letter: char) -> bool {
        let Some(disk) = self.disk(letter.to_ascii_uppercase()) else {
            return false;
        };
        let root = disk.root.clone();
        let letter = disk.letter.to_ascii_uppercase();
        if !self.start_disk_index(&root, true) {
            return false;
        }
        self.queued_disks.remove(&letter);
        self.started_disks.insert(letter);
        true
    }

    fn disk(&self, letter: char) -> Option<&DiskInfo> {
        self.state
            .disks
            .iter()
            .find(|disk| disk.letter.eq_ignore_ascii_case(&letter))
    }

    fn queue_configured_disks(&mut self) {
        let volumes = self
            .conn
            .as_ref()
            .and_then(|conn| list_volumes(conn).ok())
            .unwrap_or_default();
        let mut queued = BTreeSet::new();
        for disk in &self.state.disks {
            let letter = disk.letter.to_ascii_uppercase();
            if self.disk_decision(disk) != Some(DiskDecision::Yes) {
                continue;
            }
            let indexed = volumes.iter().any(|volume| {
                volume.indexed_at.is_some()
                    && volume
                        .mount
                        .trim_end_matches(['\\', '/'])
                        .eq_ignore_ascii_case(disk.root.trim_end_matches(['\\', '/']))
            });
            if self.queued_disks.contains(&letter)
                || (!indexed && !self.started_disks.contains(&letter))
            {
                queued.insert(letter);
            }
        }
        self.queued_disks = queued;
    }

    fn start_queued_disk(&mut self) {
        if matches!(
            self.index_job_state(),
            IndexJobState::Indexing { .. }
                | IndexJobState::Failed {
                    next_retry_at: Some(_),
                    ..
                }
        ) {
            return;
        }
        let Some(disk) = self
            .state
            .disks
            .iter()
            .find(|disk| {
                self.queued_disks
                    .contains(&disk.letter.to_ascii_uppercase())
            })
            .cloned()
        else {
            return;
        };
        let letter = disk.letter.to_ascii_uppercase();
        self.queued_disks.remove(&letter);
        self.started_disks.insert(letter);
        self.start_disk_index(&disk.root, false);
    }

    fn start_disk_index(&mut self, root: &str, manual: bool) -> bool {
        let started = self.indexer.trigger_disk(&self.paths.home, root, manual);
        if started || matches!(self.indexer.state(), IndexJobState::Failed { .. }) {
            self.last_index_disk = Some(root.to_owned());
            self.last_index_finished_at = None;
        }
        started
    }

    pub fn set_autostart(&mut self, enabled: bool) -> Result<()> {
        #[cfg(windows)]
        {
            use crate::autostart::{self, AutostartAction, RegistryStore, RunStore};

            let mut store = RegistryStore;
            let previous = store.get()?;
            let action = if enabled {
                AutostartAction::Enable
            } else {
                AutostartAction::Disable
            };
            autostart::run_platform(action)?;
            self.write_registry_setting("autostart", enabled, || match previous {
                Some(value) => store.set(&value),
                None => store.remove(),
            })?;
        }
        #[cfg(not(windows))]
        write_bool_key(&self.paths.config, "autostart", enabled)?;
        self.config.config.autostart = enabled;
        Ok(())
    }

    pub fn set_hotkey(&mut self, raw: &str) -> Result<HotkeyBinding> {
        let binding = crate::hotkey::parse(raw)?;
        write_string_key(&self.paths.config, "hotkey", &binding.label)?;
        self.config.config.hotkey.clone_from(&binding.label);
        self.state.hotkey_draft.clone_from(&binding.label);
        Ok(binding)
    }

    #[cfg(any(windows, test))]
    pub(crate) fn restore_hotkey(&mut self, previous: String) -> Result<()> {
        self.config.config.hotkey.clone_from(&previous);
        self.state.hotkey_draft = previous;
        write_string_key(&self.paths.config, "hotkey", &self.state.hotkey_draft)
    }

    pub fn set_update_policy(&mut self, mode: UpdateCheckMode) -> Result<()> {
        write_string_key(&self.paths.config, "update_check", mode.as_str())?;
        self.config.config.update_check = mode;
        Ok(())
    }

    pub fn set_intercept_win_search(&mut self, enabled: bool) -> Result<()> {
        write_bool_key(&self.paths.config, "intercept_win_search", enabled)?;
        self.config.config.intercept_win_search = enabled;
        Ok(())
    }

    pub fn set_context_menu(&mut self, enabled: bool) -> Result<()> {
        use crate::integration::context_menu::{apply, is_enabled, remove};

        self.set_shell_integration("context_menu", enabled, is_enabled, apply, remove)?;
        self.config.config.context_menu = enabled;
        Ok(())
    }

    pub fn set_default_app(&mut self, enabled: bool) -> Result<()> {
        use crate::integration::default_app::{apply, is_enabled, remove};

        self.set_shell_integration("default_app", enabled, is_enabled, apply, remove)?;
        self.config.config.default_app = enabled;
        Ok(())
    }

    fn set_shell_integration(
        &self,
        key: &str,
        enabled: bool,
        is_enabled: fn() -> Result<bool>,
        apply: fn(&str) -> Result<()>,
        remove: fn() -> Result<()>,
    ) -> Result<()> {
        let previous = is_enabled()?;
        let exe = std::env::current_exe().map_err(|source| Error::Io {
            context: "locate Tachyon executable",
            source,
        })?;
        let set = |enabled| {
            if enabled {
                apply(&exe.to_string_lossy())
            } else {
                remove()
            }
        };
        if let Err(error) = set(enabled) {
            return Self::restore_registry_setting(error, || set(previous));
        }
        self.write_registry_setting(key, enabled, || set(previous))
    }

    fn write_registry_setting(
        &self,
        key: &str,
        enabled: bool,
        restore: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        match write_bool_key(&self.paths.config, key, enabled) {
            Ok(()) => Ok(()),
            Err(error) => Self::restore_registry_setting(error, restore),
        }
    }

    fn restore_registry_setting(error: Error, restore: impl FnOnce() -> Result<()>) -> Result<()> {
        match restore() {
            Ok(()) => Err(error),
            Err(restore_error) => Err(Error::Io {
                context: "restore Windows setting",
                source: std::io::Error::other(format!("{restore_error}. Original error: {error}")),
            }),
        }
    }

    pub fn trigger_manual_update_check(&mut self) {
        if self.manual_update.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let path = self.paths.ui_db.clone();
        match std::thread::Builder::new()
            .name("tachyon-update-manual".into())
            .spawn(move || {
                let _ = tx.send(crate::update_check::run_manual_check(&path));
            }) {
            Ok(_) => {
                self.manual_update = Some(rx);
                self.state.set_notice("Checking for updates…", false);
            }
            Err(error) => {
                self.state
                    .set_notice(format!("Could not start update check. {error}"), true);
            }
        }
    }

    pub fn manual_update_pending(&self) -> bool {
        self.manual_update.is_some()
    }

    pub fn poll_manual_update(&mut self) {
        let Some(rx) = &self.manual_update else {
            return;
        };
        let (notice, is_error) = match rx.try_recv() {
            Ok(Ok(outcome)) => {
                if self.ledger.is_none() {
                    self.ledger = UiLedger::open(&self.paths.ui_db).ok();
                }
                self.refresh_available_update();
                let message = if outcome.latest <= outcome.current {
                    format!("Tachyon v{} is up to date.", outcome.current)
                } else {
                    format!("Latest release is v{}.", outcome.latest)
                };
                (message, false)
            }
            Ok(Err(error)) => (format!("Update check failed. {error}"), true),
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => ("Update check ended early.".into(), true),
        };
        self.manual_update = None;
        self.state.set_notice(notice, is_error);
    }

    pub fn update_install_phase(&self) -> UpdateInstallPhase {
        let phase = self
            .update_install_phase
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone();
        if phase == UpdateInstallPhase::Installing && crate::update_check::install_retry_due() {
            return UpdateInstallPhase::Error("Installer is taking longer than expected".into());
        }
        phase
    }

    pub fn start_one_click_update(&self) -> bool {
        self.state.available_update.as_ref().is_some_and(|avail| {
            crate::update_check::spawn_one_click_update(
                avail.version,
                Arc::clone(&self.update_install_phase),
            )
        })
    }

    pub fn dismiss_available_update(&mut self) -> Result<()> {
        if let (Some(ledger), Some(avail)) = (&self.ledger, &self.state.available_update) {
            ledger.dismiss_update_version(&avail.version.to_string())?;
        }
        self.state.available_update = None;
        self.reset_update_install_phase();
        Ok(())
    }

    fn reset_update_install_phase(&self) {
        *self
            .update_install_phase
            .lock()
            .unwrap_or_else(|err| err.into_inner()) = UpdateInstallPhase::Idle;
    }

    /// Called each time the palette is shown: reloads settings when the file changed, reopens the
    /// read-only index, refreshes the program list, history and status.
    pub fn on_show(&mut self) {
        self.state.expire_notice_if_due();
        if let Err(e) = self.config.reload_if_changed() {
            self.state
                .set_notice(format!("Could not reload settings. {e}"), true);
        }
        self.state.disks = discover_fixed_disks();
        self.state
            .hotkey_draft
            .clone_from(&self.config.config.hotkey);
        self.roots = program_roots(&self.env);
        self.reopen_index();
        if self.conn.is_none()
            && (!cfg!(windows) || !self.state.disks.iter().any(|disk| disk.is_system))
        {
            self.indexer.maybe_auto_start(&self.paths.home, false);
        }
        self.queue_configured_disks();
        self.start_queued_disk();
        if let Some(l) = &self.ledger {
            self.state.history = l.history(200).unwrap_or_default();
        }
        self.refresh_available_update();
        self.state.reset_for_show();
        self.page = 0;
        self.watch = None;
    }

    fn reopen_index(&mut self) {
        match open_readonly(&self.paths.db, self.config.config.busy_timeout_ms) {
            Ok(conn) => {
                self.conn = Some(conn);
                self.open_error = None;
            }
            Err(Error::NotFound(_)) => {
                self.conn = None;
                self.open_error = None;
            }
            Err(error) => {
                self.conn = None;
                self.open_error = Some(error.to_string());
            }
        }
        self.reload_programs();
        self.refresh_index_status();
    }

    /// Walks the program roots on its own thread. `on_show` runs on the UI thread, and a walk
    /// over the index is a lookup per folder, so it must not delay the first frame of a show.
    /// The previous list stays in use until the new one arrives, one load runs at a time, and an
    /// overlapping request queues a single follow-up load while advancing the generation so the
    /// obsolete list is dropped when it finishes.
    fn reload_programs(&mut self) {
        if self.conn.is_none() {
            self.program_generation += 1;
            self.programs.clear();
            self.program_reload_queued = false;
            return;
        }
        if self.program_job.is_some() {
            self.program_generation += 1;
            self.program_reload_queued = true;
            return;
        }
        self.program_reload_queued = false;
        let db = self.paths.db.clone();
        let roots = self.roots.clone();
        let busy = self.config.config.busy_timeout_ms;
        self.program_generation += 1;
        let generation = self.program_generation;
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("tachyon-programs".to_string())
            .spawn(move || {
                let programs = open_readonly(&db, busy)
                    .and_then(|conn| load_programs(&conn, &roots))
                    .unwrap_or_default();
                let _ = tx.send(ProgramList {
                    generation,
                    programs,
                });
            });
        if spawned.is_ok() {
            self.program_job = Some(rx);
        }
    }

    /// True while a background program walk has not reported yet.
    pub fn programs_pending(&self) -> bool {
        self.program_job.is_some()
    }

    /// Takes a finished program list. True when a current list arrived, so the open query runs
    /// again. Clears the slot on disconnect so a crashed worker never spins repaints or blocks
    /// later reloads.
    pub fn poll_programs(&mut self) -> bool {
        let Some(rx) = &self.program_job else {
            return false;
        };
        match rx.try_recv() {
            Ok(list) => {
                self.program_job = None;
                let applied = list.generation == self.program_generation;
                if applied {
                    self.programs = list.programs;
                }
                if self.program_reload_queued {
                    self.program_reload_queued = false;
                    self.reload_programs();
                }
                applied
            }
            Err(mpsc::TryRecvError::Empty) => false,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.program_job = None;
                if self.program_reload_queued {
                    self.program_reload_queued = false;
                    self.reload_programs();
                }
                false
            }
        }
    }

    fn refresh_index_status(&mut self) {
        self.index_ready = self.conn.as_ref().is_some_and(|conn| {
            conn.query_row("SELECT EXISTS (SELECT 1 FROM tachyon_files)", [], |r| {
                r.get(0)
            })
            .unwrap_or(false)
        });
        // A database that failed to open or cannot be read is distinct from a missing database,
        // so a 0-byte or damaged index reports the error instead of "nothing is indexed yet".
        self.state.status = match &self.conn {
            Some(conn) => match derive_status(conn, self.service) {
                Ok(status) => status,
                Err(error) => IndexerStatus {
                    state: IndexerState::Stale {
                        reason: format!("the index cannot be read. {error}"),
                    },
                    offline: 0,
                },
            },
            None => match &self.open_error {
                Some(error) => IndexerStatus {
                    state: IndexerState::Stale {
                        reason: format!("the index cannot be read. {error}"),
                    },
                    offline: 0,
                },
                None => IndexerStatus {
                    state: IndexerState::Stale {
                        reason: "nothing is indexed yet".into(),
                    },
                    offline: 0,
                },
            },
        };
    }

    pub fn index_ready(&self) -> bool {
        self.index_ready
    }

    pub fn start_indexing(&mut self) {
        if self.indexer.trigger_manual(&self.paths.home) {
            self.last_index_disk = None;
            self.last_index_finished_at = None;
        }
    }

    pub fn retry_indexing(&mut self) {
        if let Some(root) = self.last_index_disk.clone() {
            let manual = matches!(
                self.indexer.state(),
                IndexJobState::Failed { manual: true, .. }
            );
            self.start_disk_index(&root, manual);
        } else {
            self.start_indexing();
        }
    }

    pub fn index_job_state(&self) -> IndexJobState {
        let mut state = self.indexer.state();
        if let IndexJobState::Failed {
            manual: false,
            next_retry_at,
            ..
        } = &mut state
        {
            if self.last_index_disk.as_ref().is_some_and(|root| {
                !self.state.disks.iter().any(|disk| {
                    disk.root == *root && self.disk_decision(disk) == Some(DiskDecision::Yes)
                })
            }) {
                *next_retry_at = None;
            }
        }
        state
    }

    pub fn poll_indexer(&mut self) -> bool {
        if matches!(
            self.index_job_state(),
            IndexJobState::Failed {
                next_retry_at: Some(_),
                ..
            }
        ) {
            self.indexer.poll_retry(&self.paths.home);
        }
        let refreshed = self.apply_index_job_state(self.indexer.state());
        self.start_queued_disk();
        refreshed
    }

    pub fn index_poll_pending(&self) -> bool {
        !self.queued_disks.is_empty()
            || match self.index_job_state() {
                IndexJobState::Indexing { .. } => true,
                IndexJobState::Failed { next_retry_at, .. } => next_retry_at.is_some(),
                IndexJobState::Succeeded { finished_at } => {
                    self.last_index_finished_at != Some(finished_at)
                }
                IndexJobState::Idle => false,
            }
    }

    fn apply_index_job_state(&mut self, state: IndexJobState) -> bool {
        let IndexJobState::Succeeded { finished_at } = state else {
            return false;
        };
        if self.last_index_finished_at == Some(finished_at) {
            return false;
        }
        self.last_index_finished_at = Some(finished_at);
        self.service = tachyon_idx::service::query_service_state();
        self.reopen_index();
        self.watch = None;
        true
    }

    fn refresh_available_update(&mut self) {
        if matches!(
            self.update_install_phase(),
            UpdateInstallPhase::Idle | UpdateInstallPhase::Error(_)
        ) {
            let available = crate::update_check::cached_available_update(self.ledger.as_ref());
            if available.as_ref().map(|avail| avail.version)
                != self
                    .state
                    .available_update
                    .as_ref()
                    .map(|avail| avail.version)
            {
                self.reset_update_install_phase();
            }
            self.state.available_update = available;
        }
    }

    fn now() -> i64 {
        chrono::Utc::now().timestamp()
    }

    /// Runs the query for the current input (first page).
    pub fn search(&mut self) -> Result<()> {
        self.page = 0;
        self.run_query(false)
    }

    /// Fetches the next page when the list is near its end.
    pub fn load_more(&mut self) -> Result<()> {
        if !self.state.more {
            return Ok(());
        }
        self.page += 1;
        self.run_query(true)
    }

    fn run_query(&mut self, append: bool) -> Result<()> {
        let Some(conn) = self.conn.as_ref() else {
            self.state.results.clear();
            return Ok(());
        };
        let cfg = &self.config.config;
        let limit = cfg.max_results;
        let (extras, program_roots, frecency, pins) = if self.state.input.trim().is_empty() {
            self.state.pinned.clear();
            (
                Vec::new(),
                Vec::new(),
                Default::default(),
                Default::default(),
            )
        } else {
            let now = Self::now();
            let mut extras = self.programs.clone();
            let (frecency, pins) = match &self.ledger {
                Some(l) => {
                    for p in l.recent_launch_paths(LAUNCH_CANDIDATES).unwrap_or_default() {
                        extras.push(ledger_row(&p));
                    }
                    for p in l.pinned_paths(&self.state.input).unwrap_or_default() {
                        extras.push(ledger_row(&p));
                    }
                    (
                        l.frecency_map(now).unwrap_or_default(),
                        l.pin_keys(&self.state.input).unwrap_or_default(),
                    )
                }
                None => Default::default(),
            };
            self.state.pinned = pins.clone();
            (extras, self.roots.clone(), frecency, pins)
        };
        let mut ctx = QueryContext {
            extras,
            program_roots,
            frecency,
            pins,
            access: Some(&mut self.access),
            ..Default::default()
        };
        let offset = if append { self.state.results.len() } else { 0 };
        let filter = QueryFilter {
            limit,
            offset,
            root: self.state.scope.as_ref().map(|s| s.folder.clone()),
            show_hidden: cfg.show_hidden,
            ..Default::default()
        };
        let resp = query_with(conn, &self.state.input, &filter, &mut ctx)?;
        let stale = resp.stale;
        self.state.apply_response(resp, append);
        self.prune_missing();
        if stale && self.watch.is_none() {
            self.start_watch();
        } else if !stale {
            self.watch = None;
        }
        Ok(())
    }

    fn start_watch(&mut self) {
        let Some(mark) = self.conn.as_ref().and_then(|c| index_mark(c).ok()) else {
            return;
        };
        refresh::request(&self.paths.db);
        let now = Instant::now();
        self.watch = Some(RefreshWatch {
            mark,
            since: now,
            checked: now,
        });
    }

    /// True while a refresh is pending; the window then repaints every [`REFRESH_CHECK`].
    pub fn refresh_pending(&self) -> bool {
        self.watch.is_some()
    }

    /// Checks the index mark at most every [`REFRESH_CHECK`]. When it moved, runs the current
    /// input again and keeps the selected path selected, so the list updates without a jump.
    /// Returns true when the results were replaced.
    pub fn poll_refresh(&mut self) -> bool {
        let Some(mut w) = self.watch else {
            return false;
        };
        if w.checked.elapsed() < REFRESH_CHECK {
            return false;
        }
        if w.since.elapsed() >= REFRESH_GIVE_UP {
            self.watch = None;
            return false;
        }
        w.checked = Instant::now();
        self.watch = Some(w);
        let Some(mark) = self.conn.as_ref().and_then(|c| index_mark(c).ok()) else {
            return false;
        };
        if mark == w.mark {
            return false;
        }
        if mark.settled() {
            self.watch = None;
        } else if let Some(x) = self.watch.as_mut() {
            x.mark = mark;
        }
        self.refresh_index_status();
        if self.state.input.trim().is_empty() {
            return false;
        }
        let keep = self.state.selected_result().map(|r| r.path.clone());
        let shown = self.state.results.len();
        let watch = self.watch;
        self.page = 0;
        if self.run_query(false).is_err() {
            return false;
        }
        // `run_query` restarts or clears the watch from the new answer; the mark decides here.
        self.watch = watch;
        while self.state.more && self.state.results.len() < shown {
            let before = self.state.results.len();
            if self.load_more().is_err() || self.state.results.len() == before {
                break;
            }
            self.watch = watch;
        }
        if let Some(path) = keep {
            if let Some(i) = self.state.results.iter().position(|r| r.path == path) {
                self.state.selected = i;
            } else {
                self.state.selected = self
                    .state
                    .selected
                    .min(self.state.results.len().saturating_sub(1));
            }
        }
        true
    }

    /// Drops ledger-sourced rows (no volume) whose file is gone, and forgets them.
    fn prune_missing(&mut self) {
        let gone: Vec<String> = self
            .state
            .results
            .iter()
            .filter(|r| r.volume_id == 0 && !Path::new(&r.path).exists())
            .map(|r| r.path.clone())
            .collect();
        if gone.is_empty() {
            return;
        }
        if let Some(l) = &self.ledger {
            let _ = l.forget_paths(&gone);
        }
        self.state.results.retain(|r| !gone.contains(&r.path));
        self.state.selected = self
            .state
            .selected
            .min(self.state.results.len().saturating_sub(1));
    }

    /// Performs a verb on the selected result. Launches record history and frecency.
    pub fn perform(&mut self, cmd: Command, runner: &mut dyn VerbRunner) -> Result<()> {
        let Some(row) = self.state.selected_result().cloned() else {
            return Ok(());
        };
        let path = Path::new(&row.path).to_path_buf();
        let (verb, launch) = match cmd {
            Command::Open => (Verb::Open, true),
            Command::RunAsAdmin => (Verb::RunAsAdmin, true),
            Command::OpenWith => (Verb::OpenWith, true),
            Command::Reveal => (Verb::Reveal, false),
            Command::CopyPath => (Verb::CopyPath, false),
            Command::CopyFile => (Verb::CopyFile, false),
            Command::TogglePin => {
                if let Some(l) = &self.ledger {
                    l.toggle_pin(&self.state.input, &row.path, Self::now())?;
                    self.search()?;
                }
                return Ok(());
            }
            _ => return Ok(()),
        };
        runner.run(verb, &path)?;
        if launch {
            if let Some(l) = &self.ledger {
                l.record_launch(&row.path, Self::now())?;
                l.record_query(&self.state.input, Self::now())?;
            }
        }
        Ok(())
    }

    pub fn set_scope(&mut self, folder: Option<String>) {
        self.state.scope = folder.map(|f| Scope {
            label: crate::scope::chip_label(&f),
            folder: f,
        });
    }
}

fn ledger_row(path: &str) -> QueryResultRow {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path).to_string();
    QueryResultRow {
        volume_id: 0,
        frn: 0,
        name,
        path: path.to_string(),
        kind: "file".to_string(),
        size: None,
        mtime: None,
        attrs: 0,
        match_kind: MatchKind::Literal,
    }
}

fn save_window_size(path: &Path, width: u32, height: u32, maximized: bool) -> Result<()> {
    // Commit the three settings together so a failed write keeps the previous preset.
    static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);
    fn save(path: &Path, width: u32, height: u32, maximized: bool) -> io::Result<()> {
        let (raw, path, permissions) = match fs::read_to_string(path) {
            Ok(raw) => {
                let path = fs::canonicalize(path)?;
                let permissions = fs::metadata(&path)?.permissions();
                (raw, path, Some(permissions))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                (String::new(), path.to_owned(), None)
            }
            Err(error) => return Err(error),
        };
        let existing = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
        let mut updated = existing.to_owned();
        for (key, value) in [
            ("window_width", width.to_string()),
            ("window_height", height.to_string()),
            ("window_maximized", maximized.to_string()),
        ] {
            updated = set_key_in_text(&updated, key, &value);
        }
        Config::parse(&updated).map_err(io::Error::other)?;
        let (temp, mut file) = loop {
            let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let temp =
                path.with_file_name(format!(".tachyon-window-{}-{id}.tmp", std::process::id()));
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)
            {
                Ok(file) => break (temp, file),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        };
        let written = (|| {
            if let Some(permissions) = permissions {
                file.set_permissions(permissions)?;
            }
            file.write_all(updated.as_bytes())?;
            file.sync_all()
        })();
        drop(file);
        let result = written.and_then(|()| fs::rename(&temp, path));
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }
    save(path, width, height, maximized).map_err(|source| Error::Io {
        context: "save window size",
        source,
    })
}

/// The folded key under which pins for the current input are stored.
pub fn pin_key_of(input: &str) -> String {
    query_key(input)
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use tachyon_core::db::{open_writer, set_meta, upsert_volume};

    fn row(name: &str) -> QueryResultRow {
        ledger_row(&format!(r"C:\x\{name}"))
    }

    fn resp(n: usize, more: bool, total: Option<usize>) -> QueryResponse {
        QueryResponse {
            stale: false,
            results: (0..n).map(|i| row(&format!("f{i}"))).collect(),
            offset: 0,
            more,
            total_hint: total,
            sizes_partial: false,
            filtered_by_access: 0,
        }
    }

    #[test]
    fn key_table() {
        let mut s = PaletteState::default();
        s.input = "x".into();
        s.apply_response(resp(3, false, Some(3)), false);
        let k = |s: &mut PaletteState, key, m| s.handle_key(key, m);
        assert_eq!(k(&mut s, Key::Enter, Mods::NONE), Command::Open);
        assert_eq!(k(&mut s, Key::Enter, Mods::CTRL), Command::Reveal);
        assert_eq!(k(&mut s, Key::Enter, Mods::SHIFT), Command::RunAsAdmin);
        assert_eq!(k(&mut s, Key::Char('o'), Mods::CTRL), Command::OpenWith);
        assert_eq!(k(&mut s, Key::Char('c'), Mods::CTRL), Command::CopyPath);
        assert_eq!(
            k(&mut s, Key::Char('C'), Mods::CTRL_SHIFT),
            Command::CopyFile
        );
        assert_eq!(k(&mut s, Key::Char('p'), Mods::CTRL), Command::TogglePin);
        assert_eq!(k(&mut s, Key::Escape, Mods::NONE), Command::Hide);
        assert_eq!(k(&mut s, Key::Char('z'), Mods::NONE), Command::None);
    }

    #[test]
    fn selection_moves_and_clamps() {
        let mut s = PaletteState::default();
        s.input = "x".into();
        s.apply_response(resp(3, false, Some(3)), false);
        s.handle_key(Key::Down, Mods::NONE);
        s.handle_key(Key::Down, Mods::NONE);
        s.handle_key(Key::Down, Mods::NONE);
        assert_eq!(s.selected, 2);
        assert_eq!(s.handle_key(Key::Up, Mods::NONE), Command::None);
        assert_eq!(s.selected, 1);
    }

    #[test]
    fn down_near_the_end_requests_the_next_page() {
        let mut s = PaletteState::default();
        s.input = "x".into();
        s.apply_response(resp(20, true, None), false);
        for _ in 0..10 {
            assert_eq!(s.handle_key(Key::Down, Mods::NONE), Command::None);
        }
        let mut loads = 0;
        for _ in 0..6 {
            if s.handle_key(Key::Down, Mods::NONE) == Command::LoadMore {
                loads += 1;
            }
        }
        assert!(loads >= 1);
        s.apply_response(resp(20, false, Some(40)), true);
        assert_eq!(s.results.len(), 40);
        assert_eq!(s.count_text(), "40 results");
    }

    #[test]
    fn history_walks_back_and_forward() {
        let mut s = PaletteState::default();
        s.history = vec!["newest".into(), "older".into(), "oldest".into()];
        assert_eq!(s.handle_key(Key::Up, Mods::NONE), Command::Requery);
        assert_eq!(s.input, "newest");
        // first row selected: Up again goes further back
        assert_eq!(s.handle_key(Key::Up, Mods::NONE), Command::Requery);
        assert_eq!(s.input, "older");
        s.handle_key(Key::Up, Mods::NONE);
        s.handle_key(Key::Up, Mods::NONE);
        assert_eq!(s.input, "oldest", "clamped at the oldest");
        assert_eq!(s.handle_key(Key::Down, Mods::NONE), Command::Requery);
        assert_eq!(s.input, "older");
        s.on_input_edited();
        s.input = "typed".into();
        s.apply_response(resp(2, false, Some(2)), false);
        s.selected = 1;
        assert_eq!(
            s.handle_key(Key::Up, Mods::NONE),
            Command::None,
            "moves selection"
        );
        assert_eq!(s.selected, 0);
    }

    #[test]
    fn a_new_showing_starts_history_at_the_newest_entry() {
        let mut s = PaletteState::default();
        s.history = vec!["newest".into(), "older".into()];
        s.handle_key(Key::Up, Mods::NONE);
        s.handle_key(Key::Up, Mods::NONE);
        assert_eq!(s.input, "older");
        s.more = true;
        s.total_hint = Some(9);
        s.reset_for_show();
        assert!(s.input.is_empty() && s.results.is_empty() && !s.more);
        assert_eq!(s.total_hint, None);
        assert_eq!(s.handle_key(Key::Up, Mods::NONE), Command::Requery);
        assert_eq!(s.input, "newest", "cursor was reset");
    }

    #[test]
    fn backspace_on_empty_input_clears_the_scope_chip() {
        let mut s = PaletteState::default();
        assert_eq!(s.handle_key(Key::Backspace, Mods::NONE), Command::None);
        s.scope = Some(Scope {
            folder: r"C:\a".into(),
            label: "C:\\a".into(),
        });
        assert_eq!(
            s.handle_key(Key::Backspace, Mods::NONE),
            Command::ClearScope
        );
        s.input = "x".into();
        assert_eq!(s.handle_key(Key::Backspace, Mods::NONE), Command::None);
    }

    #[test]
    fn count_text_and_empty_text() {
        let mut s = PaletteState::default();
        s.input = "zzz".into();
        assert_eq!(s.count_text(), "No results");
        assert_eq!(s.empty_text().as_deref(), Some("No matches"));
        s.status = IndexerStatus {
            state: IndexerState::CatchingUp { volumes: 2 },
            offline: 1,
        };
        assert!(s.empty_text().unwrap().contains("may be behind"));
        assert_eq!(s.status_line(), "Catching up on 2 volumes; 1 drive offline");
        s.status.state = IndexerState::Stale {
            reason: r"D:\ is stale".into(),
        };
        assert_eq!(
            s.empty_text().unwrap(),
            r"No matches. Index may be behind: D:\ is stale; 1 drive offline",
            "says it once"
        );
        s.status.state = IndexerState::CatchingUp { volumes: 2 };
        s.apply_response(resp(50, true, None), false);
        assert_eq!(s.count_text(), "50+ results");
        assert!(s.empty_text().is_none());
    }

    fn db(label: &str) -> (std::path::PathBuf, Connection) {
        let dir = std::env::temp_dir().join(format!("tachyon-pal-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let conn = open_writer(&dir.join("sugu.sqlite"), 2000).unwrap();
        (dir, conn)
    }

    fn disk(letter: char, is_system: bool) -> DiskInfo {
        DiskInfo {
            letter,
            root: format!("{letter}:\\"),
            label: String::new(),
            total_bytes: None,
            is_system,
        }
    }

    #[test]
    fn decide_disk_persists_explicit_policy_and_keeps_prompt_later_for_the_session() {
        let (dir, conn) = db("disk-policy");
        drop(conn);
        let paths = Paths::from_home(dir.clone());
        let cfg = ConfigCache::load(&paths.config).unwrap();
        let mut ctl = PaletteController::new(paths, cfg, ProgramEnv::default());
        ctl.state.disks = vec![disk('C', true), disk('D', false), disk('E', false)];

        ctl.decide_disk('d', DiskDecision::Later).unwrap();
        assert!(ctl.session_later_disks.contains("D"));
        assert!(!ctl.paths.config.exists());

        ctl.decide_disk('d', DiskDecision::No).unwrap();
        assert!(!ctl.session_later_disks.contains("D"));
        let saved = Config::load(&ctl.paths.config).unwrap();
        assert_eq!(saved.disk_policies["D"], DiskDecision::No);
        assert_eq!(
            ctl.disk_decision(&ctl.state.disks[1]),
            Some(DiskDecision::No)
        );

        ctl.save_disk_decision('e', DiskDecision::Later).unwrap();
        let saved = Config::load(&ctl.paths.config).unwrap();
        assert_eq!(saved.disk_policies["E"], DiskDecision::Later);
        assert!(!ctl.session_later_disks.contains("E"));
        assert!(ctl.decide_disk('q', DiskDecision::Yes).is_err());
        assert_eq!(ctl.config.config.disk_policies, saved.disk_policies);

        // An empty root keeps this policy test from starting an indexer process.
        ctl.state.disks[1].root.clear();
        ctl.decide_disk('d', DiskDecision::Later).unwrap();
        assert!(ctl.session_later_disks.contains("D"));
        ctl.decide_disk('d', DiskDecision::Yes).unwrap();
        assert!(!ctl.session_later_disks.contains("D"));
        let saved = Config::load(&ctl.paths.config).unwrap();
        assert_eq!(saved.disk_policies["D"], DiskDecision::Yes);
        assert_eq!(
            ctl.disk_decision(&ctl.state.disks[1]),
            Some(DiskDecision::Yes)
        );

        drop(ctl);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn queues_the_system_disk_until_it_is_indexed() {
        let (dir, conn) = db("queue-system-disk");
        let paths = Paths::from_home(dir.clone());
        let cfg = ConfigCache::load(&paths.config).unwrap();
        let mut ctl = PaletteController::new(paths, cfg, ProgramEnv::default());
        ctl.state.disks = vec![disk('C', true)];

        ctl.queue_configured_disks();
        assert_eq!(ctl.queued_disks, BTreeSet::from(['C']));

        ctl.queued_disks.clear();
        ctl.reopen_index();
        assert!(ctl.conn.is_some());
        ctl.queue_configured_disks();
        assert_eq!(ctl.queued_disks, BTreeSet::from(['C']));

        ctl.queued_disks.clear();
        let id = upsert_volume(&conn, r"C:\", None, "usn", None, None, "idle").unwrap();
        conn.execute(
            "UPDATE tachyon_volumes SET indexed_at = 1 WHERE id = ?1",
            [id],
        )
        .unwrap();
        ctl.queue_configured_disks();
        assert!(ctl.queued_disks.is_empty());

        drop(ctl);
        drop(conn);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pending_disk_prompt_advances_in_drive_order() {
        let (dir, conn) = db("disk-prompt");
        drop(conn);
        let paths = Paths::from_home(dir.clone());
        let cfg = ConfigCache::load(&paths.config).unwrap();
        let mut ctl = PaletteController::new(paths, cfg, ProgramEnv::default());
        let (d, e, f) = (disk('D', false), disk('E', false), disk('F', false));
        ctl.state.disks = vec![disk('Z', true), f.clone(), e.clone(), d.clone()];

        assert_eq!(ctl.pending_disk_prompt(), Some(d));
        ctl.decide_disk('D', DiskDecision::Later).unwrap();
        assert_eq!(ctl.pending_disk_prompt(), Some(e));
        ctl.decide_disk('E', DiskDecision::No).unwrap();
        assert_eq!(ctl.pending_disk_prompt(), Some(f));
        ctl.decide_disk('Z', DiskDecision::No).unwrap();
        ctl.state.disks[1].root.clear();
        ctl.reopen_index();
        ctl.set_auto_index_new_disks(true).unwrap();
        assert!(
            Config::load(&ctl.paths.config)
                .unwrap()
                .auto_index_new_disks
        );
        assert!(ctl.started_disks.contains(&'F'));
        assert_eq!(ctl.pending_disk_prompt(), None);

        drop(ctl);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn set_window_size_saves_the_preset_and_maximized_state_together() {
        let (dir, conn) = db("window-size");
        drop(conn);
        let paths = Paths::from_home(dir.clone());
        fs::write(&paths.config, "# Keep this comment\n[disks]\nD = 'no'\n").unwrap();
        let cfg = ConfigCache::load(&paths.config).unwrap();
        let mut ctl = PaletteController::new(paths, cfg, ProgramEnv::default());

        for (width, height, maximized) in [(680, 480, false), (1080, 700, true)] {
            ctl.set_window_size(width, height, maximized).unwrap();
            let saved = Config::load(&ctl.paths.config).unwrap();
            assert_eq!(saved.window_width, width);
            assert_eq!(saved.window_height, height);
            assert_eq!(saved.window_maximized, maximized);
            assert_eq!(saved.disk_policies["D"], DiskDecision::No);
            assert_eq!(saved, ctl.config.config);
        }
        assert!(fs::read_to_string(&ctl.paths.config)
            .unwrap()
            .contains("# Keep this comment\n[disks]\nD = 'no'\n"));

        let previous = ctl.config.config.clone();
        let malformed = "window_width = [";
        fs::write(&ctl.paths.config, malformed).unwrap();
        assert!(ctl.set_window_size(860, 580, false).is_err());
        assert_eq!(ctl.config.config, previous);
        assert_eq!(fs::read_to_string(&ctl.paths.config).unwrap(), malformed);

        drop(ctl);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn expire_notice_if_due_clears_only_information_at_the_deadline() {
        let mut state = PaletteState::default();
        assert!(!state.expire_notice_if_due());
        state.set_notice("Tachyon v1.2.0 is up to date.", false);
        assert!(!state.expire_notice_if_due());
        state.notice_set_at = Some(Instant::now() - NOTICE_DURATION);
        assert!(state.expire_notice_if_due());
        assert!(state.notice.is_none() && state.notice_set_at.is_none());

        state.set_notice("The hotkey is already in use.", true);
        state.notice_set_at = Some(Instant::now() - NOTICE_DURATION);
        assert!(!state.expire_notice_if_due());
        assert_eq!(
            state.notice.as_deref(),
            Some("The hotkey is already in use.")
        );
        state.clear_notice();
        assert!(state.notice.is_none() && state.notice_set_at.is_none());
        assert!(!state.notice_is_error);
    }

    #[test]
    fn status_derivation() {
        let (dir, conn) = db("status");
        assert!(matches!(
            derive_status(&conn, ServiceState::Running).unwrap().state,
            IndexerState::Stale { .. }
        ));
        let v = upsert_volume(&conn, r"C:\", Some(1), "usn", Some(1), Some(5), "idle").unwrap();
        let st = |svc| derive_status(&conn, svc).unwrap();
        assert_eq!(st(ServiceState::Running).state, IndexerState::Live);
        assert_eq!(st(ServiceState::Stopped).state, IndexerState::Stopped);
        assert!(matches!(
            st(ServiceState::NotInstalled).state,
            IndexerState::Stale { .. }
        ));
        set_meta(&conn, &format!("volume.{v}.phase"), "catchup").unwrap();
        assert_eq!(
            st(ServiceState::Running).state,
            IndexerState::CatchingUp { volumes: 1 }
        );
        set_meta(&conn, &format!("volume.{v}.phase"), "live").unwrap();
        let w = upsert_volume(&conn, r"E:\", Some(2), "walk", None, Some(1), "idle").unwrap();
        set_meta(&conn, &format!("volume.{w}.offline"), "1").unwrap();
        let s = st(ServiceState::Running);
        assert_eq!((s.state, s.offline), (IndexerState::Live, 1));
        conn.execute("UPDATE tachyon_volumes SET state='error' WHERE id=?1", [v])
            .unwrap();
        assert!(matches!(
            st(ServiceState::Running).state,
            IndexerState::Stale { .. }
        ));
        conn.execute("DELETE FROM tachyon_volumes WHERE id=?1", [v])
            .unwrap();
        conn.execute("UPDATE tachyon_volumes SET state='idle'", [])
            .unwrap();
        let s = st(ServiceState::NotInstalled);
        assert_eq!(s.state, IndexerState::WalkOnly);
        let _ = std::fs::remove_dir_all(&dir);
    }

    struct Recorder(Vec<(Verb, String)>);
    impl VerbRunner for Recorder {
        fn run(&mut self, verb: Verb, path: &Path) -> Result<()> {
            self.0.push((verb, path.to_string_lossy().into_owned()));
            Ok(())
        }
    }

    #[test]
    fn controller_searches_ranks_by_launches_pins_and_records() {
        let (dir, conn) = db("ctl");
        let tree = dir.join("tree");
        std::fs::create_dir_all(&tree).unwrap();
        for n in ["notes_a.txt", "notes_b.txt"] {
            std::fs::write(tree.join(n), b"x").unwrap();
        }
        let mut conn = conn;
        tachyon_idx::walk::walk_directory(
            &mut conn,
            &tree,
            &tachyon_idx::walk::WalkOptions::default(),
            1,
        )
        .unwrap();
        drop(conn);
        let paths = Paths::from_home(dir.clone());
        let cfg = ConfigCache::load(&paths.config).unwrap();
        let mut c = PaletteController::new(paths, cfg, ProgramEnv::default());
        c.on_show();
        c.state.input = "notes".into();
        c.search().unwrap();
        assert_eq!(c.state.results.len(), 2);
        let first = c.state.results[0].path.clone();
        let second = c.state.results[1].path.clone();

        // launching the second raises it above the first next time
        c.state.selected = 1;
        let mut rec = Recorder(Vec::new());
        c.perform(Command::Open, &mut rec).unwrap();
        assert_eq!(rec.0, vec![(Verb::Open, second.clone())]);
        c.search().unwrap();
        assert_eq!(c.state.results[0].path, second);

        // copy does not count as a launch; pin beats frecency
        c.state.selected = 1;
        c.perform(Command::CopyPath, &mut rec).unwrap();
        c.perform(Command::TogglePin, &mut rec).unwrap();
        assert_eq!(c.state.results[0].path, first);
        assert!(c.state.is_pinned(&c.state.results[0]));

        // history was recorded and shows on the next show
        c.on_show();
        assert_eq!(c.state.history, vec!["notes"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scope_chip_limits_results() {
        let (dir, mut conn) = db("scope");
        let tree = dir.join("tree");
        std::fs::create_dir_all(tree.join("a")).unwrap();
        std::fs::create_dir_all(tree.join("b")).unwrap();
        std::fs::write(tree.join("a/item.txt"), b"x").unwrap();
        std::fs::write(tree.join("b/item.txt"), b"x").unwrap();
        tachyon_idx::walk::walk_directory(
            &mut conn,
            &tree,
            &tachyon_idx::walk::WalkOptions::default(),
            1,
        )
        .unwrap();
        drop(conn);
        let paths = Paths::from_home(dir.clone());
        let cfg = ConfigCache::load(&paths.config).unwrap();
        let mut c = PaletteController::new(paths, cfg, ProgramEnv::default());
        c.on_show();
        c.state.input = "item".into();
        c.set_scope(Some(tree.join("a").to_string_lossy().into_owned()));
        c.search().unwrap();
        assert_eq!(c.state.results.len(), 1);
        assert!(c.state.results[0].path.contains("a"));
        c.set_scope(None);
        c.search().unwrap();
        assert_eq!(c.state.results.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stale_answer_requests_a_refresh_and_requeries_in_place() {
        let (dir, mut conn) = db("refresh");
        let tree = dir.join("tree");
        std::fs::create_dir_all(&tree).unwrap();
        for n in ["notes_a.txt", "notes_b.txt"] {
            std::fs::write(tree.join(n), b"x").unwrap();
        }
        let opts = tachyon_idx::walk::WalkOptions {
            rebuild: true,
            ..Default::default()
        };
        tachyon_idx::walk::walk_directory(&mut conn, &tree, &opts, 1).unwrap();
        conn.execute("UPDATE tachyon_volumes SET state = 'stale'", [])
            .unwrap();
        let paths = Paths::from_home(dir.clone());
        let cfg = ConfigCache::load(&paths.config).unwrap();
        let mut c = PaletteController::new(paths.clone(), cfg, ProgramEnv::default());
        c.on_show();
        c.state.input = "notes".into();
        c.search().unwrap();
        assert!(c.state.stale);
        assert!(matches!(c.state.status.state, IndexerState::Stale { .. }));
        assert!(c.refresh_pending());
        assert!(
            refresh::requested_at(&paths.db).is_some(),
            "request written"
        );
        c.state.selected = 1;
        let picked = c.state.results[1].path.clone();

        // Nothing moved yet: no requery.
        c.watch.as_mut().unwrap().checked -= REFRESH_CHECK;
        assert!(!c.poll_refresh());

        // The indexer catches up and finds a new file.
        std::fs::write(tree.join("notes_c.txt"), b"x").unwrap();
        tachyon_idx::walk::walk_directory(&mut conn, &tree, &opts, 2).unwrap();
        c.watch.as_mut().unwrap().checked -= REFRESH_CHECK;
        assert!(c.poll_refresh());
        assert_eq!(c.state.results.len(), 3);
        assert!(!c.state.stale);
        assert_eq!(c.state.status.state, IndexerState::WalkOnly);
        assert_eq!(
            c.state.selected_result().unwrap().path,
            picked,
            "selection kept"
        );
        assert!(!c.refresh_pending(), "settled index ends the watch");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opening_a_missing_index_sets_stale_status() {
        let dir = std::env::temp_dir().join(format!("tachyon-pal-nodb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let paths = Paths::from_home(dir.clone());
        let cfg = ConfigCache::load(&paths.config).unwrap();
        let mut c = PaletteController::new(paths, cfg, ProgramEnv::default());
        c.reopen_index();
        assert!(!c.index_ready());
        assert_eq!(
            c.state.status.state,
            IndexerState::Stale {
                reason: "nothing is indexed yet".into(),
            }
        );
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_save_and_keep_the_previous_config_on_error() {
        let dir = std::env::temp_dir().join(format!("tachyon-pal-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = Paths::from_home(dir.clone());
        std::fs::write(&paths.config, "# User settings\nmax_results = 24\n").unwrap();
        let cfg = ConfigCache::load(&paths.config).unwrap();
        let mut c = PaletteController::new(paths.clone(), cfg, ProgramEnv::default());

        c.set_theme_family(ThemeFamily::Pine).unwrap();
        c.set_theme(ThemeSetting::Light).unwrap();
        c.set_hide_on_blur(true).unwrap();
        c.set_intercept_win_search(true).unwrap();
        c.set_update_policy(UpdateCheckMode::Weekly).unwrap();
        #[cfg(not(windows))]
        c.set_autostart(true).unwrap();
        let binding = c.set_hotkey("alt+ctrl+h").unwrap();
        assert_eq!(binding, crate::hotkey::parse("Ctrl+Alt+H").unwrap());
        assert_eq!(c.state.hotkey_draft, binding.label);

        let saved = Config::load(&paths.config).unwrap();
        assert_eq!(saved, c.config.config);
        assert_eq!(saved.theme_family, ThemeFamily::Pine);
        assert_eq!(saved.theme, ThemeSetting::Light);
        assert_eq!(saved.update_check, UpdateCheckMode::Weekly);
        assert_eq!(saved.hotkey, "Ctrl+Alt+H");
        assert!(saved.hide_on_blur);
        assert!(saved.intercept_win_search);
        #[cfg(not(windows))]
        assert!(saved.autostart);
        assert_eq!(saved.max_results, 24);
        let original = std::fs::read_to_string(&paths.config).unwrap();
        assert!(original.contains("# User settings"));
        assert!(c.set_hotkey("Ctrl+").is_err());
        assert_eq!(std::fs::read_to_string(&paths.config).unwrap(), original);

        c.set_hotkey("Ctrl+Alt+J").unwrap();
        c.restore_hotkey(saved.hotkey.clone()).unwrap();
        assert_eq!(c.state.hotkey_draft, saved.hotkey);
        assert_eq!(c.config.config, saved);
        assert_eq!(std::fs::read_to_string(&paths.config).unwrap(), original);

        let invalid = "theme = [";
        std::fs::write(&paths.config, invalid).unwrap();
        assert!(c.set_theme(ThemeSetting::Dark).is_err());
        assert_eq!(std::fs::read_to_string(&paths.config).unwrap(), invalid);
        assert_eq!(c.config.config, saved);
        drop(c);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn poll_indexer_refreshes_a_new_success_once_and_keeps_search_input() {
        let (dir, mut writer) = db("index-success");
        let paths = Paths::from_home(dir.clone());
        let cfg = ConfigCache::load(&paths.config).unwrap();
        let mut c = PaletteController::new(paths, cfg, ProgramEnv::default());
        assert!(!c.poll_indexer());
        assert!(!c.index_ready());
        assert!(c.conn.is_none());

        let tree = dir.join("tree");
        std::fs::create_dir(&tree).unwrap();
        std::fs::write(tree.join("report.pdf"), b"pdf").unwrap();
        tachyon_idx::walk::walk_directory(
            &mut writer,
            &tree,
            &tachyon_idx::walk::WalkOptions::default(),
            1,
        )
        .unwrap();
        drop(writer);
        c.state.input = "report".into();
        let success = IndexJobState::Succeeded { finished_at: 42 };
        assert!(c.apply_index_job_state(success.clone()));
        assert!(c.index_ready());
        assert_eq!(c.state.status.state, IndexerState::WalkOnly);
        assert_eq!(c.state.input, "report");
        c.search().unwrap();
        assert_eq!(c.state.results[0].name, "report.pdf");
        assert!(!c.apply_index_job_state(success));
        drop(c);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn on_show_loads_cached_update_availability() {
        let (dir, conn) = db("update");
        drop(conn);
        let paths = Paths::from_home(dir.clone());
        let cfg = ConfigCache::load(&paths.config).unwrap();
        let mut c = PaletteController::new(paths, cfg, ProgramEnv::default());
        c.ledger
            .as_ref()
            .unwrap()
            .record_update_check_success(
                100,
                "99.0.0",
                "https://github.com/mariyaholic/tachyon/releases/tag/v99.0.0",
            )
            .unwrap();
        c.on_show();
        let avail = c.state.available_update.as_ref().unwrap();
        assert_eq!(avail.version.to_string(), "99.0.0");

        c.ledger
            .as_ref()
            .unwrap()
            .record_update_check_success(
                200,
                "100.0.0",
                "https://github.com/mariyaholic/tachyon/releases/tag/v100.0.0",
            )
            .unwrap();
        *c.update_install_phase.lock().unwrap() = UpdateInstallPhase::Downloading;
        c.on_show();
        assert_eq!(c.update_install_phase(), UpdateInstallPhase::Downloading);
        assert_eq!(
            c.state
                .available_update
                .as_ref()
                .unwrap()
                .version
                .to_string(),
            "99.0.0"
        );

        *c.update_install_phase.lock().unwrap() =
            UpdateInstallPhase::Error("Download failed".into());
        c.on_show();
        assert_eq!(c.update_install_phase(), UpdateInstallPhase::Idle);
        assert_eq!(
            c.state
                .available_update
                .as_ref()
                .unwrap()
                .version
                .to_string(),
            "100.0.0"
        );

        c.dismiss_available_update().unwrap();
        assert!(c.state.available_update.is_none());
        c.on_show();
        assert!(c.state.available_update.is_none());
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unreadable_index_says_so_instead_of_nothing_is_indexed() {
        let dir = std::env::temp_dir().join(format!("tachyon-pal-damage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let paths = Paths::from_home(dir.clone());
        // A valid SQLite file with none of the ledger tables: it opens, then every read fails.
        let scratch = Connection::open(&paths.db).unwrap();
        scratch.execute_batch("PRAGMA user_version = 3;").unwrap();
        drop(scratch);
        let cfg = ConfigCache::load(&paths.config).unwrap();
        let mut c = PaletteController::new(paths, cfg, ProgramEnv::default());
        c.on_show();
        match &c.state.status.state {
            IndexerState::Stale { reason } => {
                assert!(reason.contains("cannot be read"), "reason was {reason:?}")
            }
            other => panic!("status was {other:?}"),
        }
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_click_update_stays_idle_without_an_available_release() {
        let dir = std::env::temp_dir().join(format!("tachyon-pal-install-{}", std::process::id()));
        let paths = Paths::from_home(dir.clone());
        let cfg = ConfigCache::load(&paths.config).unwrap();
        let c = PaletteController::new(paths, cfg, ProgramEnv::default());

        assert_eq!(c.update_install_phase(), UpdateInstallPhase::Idle);
        assert!(!c.start_one_click_update());
        assert_eq!(c.update_install_phase(), UpdateInstallPhase::Idle);

        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn zero_byte_and_foreign_index_report_open_error_not_nothing_indexed() {
        for (label, bytes) in [
            ("zero", &b""[..]),
            ("foreign", &b"not a sqlite database file\n"[..]),
        ] {
            let dir = std::env::temp_dir()
                .join(format!("tachyon-pal-open-{label}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let paths = Paths::from_home(dir.clone());
            std::fs::write(&paths.db, bytes).unwrap();
            let cfg = ConfigCache::load(&paths.config).unwrap();
            let mut c = PaletteController::new(paths, cfg, ProgramEnv::default());
            c.reopen_index();
            match &c.state.status.state {
                IndexerState::Stale { reason } => {
                    assert!(
                        reason.contains("cannot be read"),
                        "{label}: reason was {reason:?}"
                    );
                }
                other => panic!("{label}: status was {other:?}"),
            }
            drop(c);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn program_job_disconnect_clears_pending_and_queues_overlapping_reload() {
        let (dir, conn) = db("prog-sm");
        drop(conn);
        let paths = Paths::from_home(dir.clone());
        let cfg = ConfigCache::load(&paths.config).unwrap();
        let mut c = PaletteController::new(paths, cfg, ProgramEnv::default());
        c.conn = Some(open_readonly(&c.paths.db, 2000).unwrap());

        // A worker thread that drops its sender without sending must clear programs_pending.
        let (tx, rx) = mpsc::channel::<ProgramList>();
        c.program_generation = 1;
        c.program_job = Some(rx);
        drop(tx);
        assert!(c.programs_pending());
        assert!(!c.poll_programs());
        assert!(!c.programs_pending());

        // An overlapping reload bumps generation, drops the obsolete list, and launches a fresh load.
        let (tx1, rx1) = mpsc::channel::<ProgramList>();
        c.program_generation = 10;
        c.program_job = Some(rx1);
        c.reload_programs();
        assert_eq!(c.program_generation, 11);
        assert!(c.program_reload_queued);
        tx1.send(ProgramList {
            generation: 10,
            programs: vec![row("stale.lnk")],
        })
        .unwrap();
        assert!(!c.poll_programs(), "stale generation is discarded");
        assert!(c.programs.is_empty());
        assert!(!c.program_reload_queued);
        assert!(c.programs_pending(), "queued follow-up reload started");
        // Wait briefly for the follow-up job to finish cleanly before deleting temp dir.
        for _ in 0..100 {
            if !c.programs_pending() {
                break;
            }
            c.poll_programs();
            std::thread::sleep(Duration::from_millis(5));
        }

        // Losing the database clears cached programs and invalidates any in-flight job.
        c.programs = vec![row("old.lnk")];
        let (tx2, rx2) = mpsc::channel::<ProgramList>();
        c.program_job = Some(rx2);
        let gen_before = c.program_generation;
        c.conn = None;
        c.reload_programs();
        assert!(c.programs.is_empty());
        assert!(c.program_generation > gen_before);
        tx2.send(ProgramList {
            generation: gen_before,
            programs: vec![row("zombie.lnk")],
        })
        .unwrap();
        assert!(!c.poll_programs());
        assert!(c.programs.is_empty());
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
