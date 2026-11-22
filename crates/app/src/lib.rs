//! Tachyon CLI & UI crate root.

pub mod actions;
pub mod autostart;
pub mod focus;
pub mod hotkey;
pub mod icon;
pub mod indexer;
pub mod integration;
pub mod motion;
pub mod palette;
pub mod placement;
pub mod scope;
#[cfg(windows)]
pub mod shell;
pub mod text;
pub mod theme;
pub mod tray;
pub mod update_check;
#[cfg(windows)]
pub mod window;

use chrono::Utc;
use clap::{Parser, Subcommand};
use std::path::{Path, PathBuf};

use actions::{execute_verb, Verb};
use tachyon_core::access::platform_filter;
use tachyon_core::config::Config;
use tachyon_core::db::{list_volumes, open_readonly, open_writer};
use tachyon_core::exit::{Error, Exit, Result};
use tachyon_core::paths::{PathEnvironment, Paths};
use tachyon_core::probe::{build_probe_doc, status_probe_exit};
use tachyon_core::query::{query_with, QueryContext, QueryFilter, QueryResponse, SortKey};
use tachyon_core::update::UpdateInstallPhase;
use tachyon_idx::service::ServiceAction;
use tachyon_idx::usn::{probe_volume_usn, validate_usn_filesystem};
use tachyon_idx::walk::{walk_directory, WalkOptions};

#[derive(Debug, Parser)]
#[command(
    name = "tachyon",
    version,
    about = "Tachyon fast filename index and resident launcher inside sugu.sqlite"
)]
pub struct Cli {
    #[arg(long)]
    pub probe: bool,
    #[arg(long)]
    pub status: bool,
    /// Use this directory for Tachyon data and settings
    #[arg(long, value_name = "DIR")]
    pub home: Option<PathBuf>,
    /// Start the palette hidden (used by the autostart entry)
    #[arg(long)]
    pub background: bool,
    /// Open the palette scoped to a folder (used by the Explorer context menu)
    #[arg(long = "in", value_name = "DIR")]
    pub scope_dir: Option<String>,
    /// Open the palette from a search-ms: or tachyon: URI
    #[arg(long, value_name = "URI")]
    pub uri: Option<String>,
    #[command(subcommand)]
    pub command: Option<Command>,
}

impl Cli {
    pub fn is_palette_launch(&self) -> bool {
        self.command.is_none() && !self.probe && !self.status
    }
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Query indexed filenames
    Query {
        text: String,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        root: Option<String>,
        /// Skip this many ranked results (paging)
        #[arg(long, default_value_t = 0)]
        offset: usize,
        /// Order: rank (default), size, date or name
        #[arg(long, default_value = "rank")]
        sort: String,
        /// Include hidden and system entries
        #[arg(long)]
        show_hidden: bool,
        /// Include entries of offline volumes
        #[arg(long)]
        include_offline: bool,
        /// Add size and modified-date columns to text output
        #[arg(short = 'l', long)]
        long: bool,
        #[arg(long)]
        json: bool,
        /// Print only paths, each terminated by NUL (for xargs -0)
        #[arg(short = '0', long = "null", conflicts_with_all = ["json", "long"])]
        null: bool,
    },
    /// Open a result by path or "(volume_id:frn)" id
    Open { target: String },
    /// Reveal a result in Explorer by path or "(volume_id:frn)" id
    Reveal { target: String },
    /// Open a result elevated (UAC prompt)
    Runas { target: String },
    /// Copy a result's full path, or with --file the file itself, to the clipboard
    Copy {
        target: String,
        #[arg(long)]
        file: bool,
    },
    /// List the open-with handlers for a result, or open it with --handler <name>
    OpenWith {
        target: String,
        #[arg(long)]
        handler: Option<String>,
    },
    /// Report volume modes, counts, and index staleness
    Status {
        #[arg(long)]
        probe: bool,
        #[arg(long)]
        json: bool,
    },
    /// Index a directory (walk) or NTFS volume (usn)
    Index {
        #[arg(long)]
        volume: Option<String>,
        #[arg(long)]
        walk: Option<PathBuf>,
        #[arg(long)]
        rebuild: bool,
        #[arg(long)]
        once: bool,
        #[arg(long)]
        follow_links: bool,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long = "exclude")]
        excludes: Vec<String>,
    },
    /// Manage per-machine indexer service (install|remove|start|stop)
    Service { action: String },
    /// Delete the index database (requires --yes) and report rebuild cost
    Wipe {
        #[arg(long)]
        yes: bool,
    },
    /// Explain why a path is or is not findable (exit 0 findable, 3 not)
    Why {
        path: String,
        #[arg(long)]
        json: bool,
    },
    /// Show or change the global hotkey
    Hotkey {
        /// `set` or `show`
        action: String,
        /// Combo for `set`, for example Ctrl+Alt+Space
        combo: Option<String>,
    },
    /// Start the palette at login: enable, disable or status
    Autostart { action: String },
    /// Emit machine-readable M0 probe document
    Probe {
        #[arg(long)]
        json: bool,
    },
    /// Check for updates, install the latest release, or configure automatic checks
    Update {
        /// Run a single HEAD check against GitHub Releases (default)
        #[arg(long)]
        check: bool,
        /// Check for and install a newer release on Windows
        #[arg(long, conflicts_with = "dismiss")]
        install: bool,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
        /// Dismiss the currently known newer version notice
        #[arg(long)]
        dismiss: bool,
        /// Set automatic check policy in tachyon.toml (off, daily, or weekly)
        #[arg(long, value_name = "POLICY")]
        set_policy: Option<String>,
    },
    /// Manage Windows shell and keyboard integrations
    Integration {
        /// Integration target: context-menu, default-app, or win-search
        target: String,
        /// Action: enable, disable, or status
        action: String,
    },
}

#[derive(Debug, Clone)]
pub struct WipeReport {
    pub removed_bytes: u64,
    /// `tachyon-ui.sqlite` (launch counts, history, pins) existed and was removed too.
    pub removed_ui_ledger: bool,
    pub rebuild_estimate_note: String,
}

pub fn wipe_database(db_path: &Path, yes: bool) -> Result<WipeReport> {
    if !yes {
        return Err(Error::Cli(
            "wipe refuses to delete the index database without --yes".to_string(),
        ));
    }

    let mut removed_bytes = 0u64;
    let wal = PathBuf::from(format!("{}-wal", db_path.display()));
    let shm = PathBuf::from(format!("{}-shm", db_path.display()));

    let ui = db_path.with_file_name(tachyon_core::ui_db::UI_DB_FILE);
    let ui_wal = PathBuf::from(format!("{}-wal", ui.display()));
    let ui_shm = PathBuf::from(format!("{}-shm", ui.display()));
    let removed_ui_ledger = ui.exists();

    for candidate in [
        db_path,
        wal.as_path(),
        shm.as_path(),
        ui.as_path(),
        ui_wal.as_path(),
        ui_shm.as_path(),
    ] {
        if candidate.exists() {
            let len = std::fs::metadata(candidate).map(|m| m.len()).unwrap_or(0);
            std::fs::remove_file(candidate).map_err(|source| Error::Io {
                context: "remove index database file",
                source,
            })?;
            removed_bytes += len;
        }
    }

    Ok(WipeReport {
        removed_bytes,
        removed_ui_ledger,
        rebuild_estimate_note:
            "Next index requires full rebuild (< 8 s per 1M names in usn mode, ~45-90 s in walk mode)"
                .to_string(),
    })
}

pub fn run(cli: Cli) -> i32 {
    run_with_error_dialog(cli, show_palette_error)
}

fn run_with_error_dialog(cli: Cli, show_dialog: impl FnOnce(&Error)) -> i32 {
    let palette_launch = cli.is_palette_launch();
    match dispatch(cli) {
        Ok(exit) => exit.code(),
        Err(err) => {
            if palette_launch {
                show_dialog(&err);
            }
            eprintln!("tachyon: {err}");
            err.exit().code()
        }
    }
}

#[cfg(windows)]
fn show_palette_error(error: &Error) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

    let message: Vec<u16> = error
        .to_string()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // Both strings end in NUL, and the dialog can run without a parent window.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            message.as_ptr(),
            windows_sys::w!("Tachyon"),
            MB_OK | MB_ICONERROR,
        );
    }
}

#[cfg(not(windows))]
fn show_palette_error(_: &Error) {}

fn dispatch(cli: Cli) -> Result<Exit> {
    let paths = match cli.home {
        Some(home) => Paths::from_home(home),
        None => Paths::resolve(&PathEnvironment::capture())?,
    };
    paths.ensure_dirs()?;
    if let Some(Command::Integration { target, action }) = &cli.command {
        let t = integration::IntegrationTarget::parse(target).ok_or_else(|| {
            Error::Cli(format!(
                "unknown integration target '{target}' (context-menu, default-app, or win-search)"
            ))
        })?;
        let a = integration::IntegrationAction::parse(action).ok_or_else(|| {
            Error::Cli(format!(
                "unknown integration action '{action}' (enable, disable, or status)"
            ))
        })?;
        if a == integration::IntegrationAction::Disable {
            let msg = integration::run_command(&paths.config, &Config::default(), t, a)?;
            println!("{msg}");
            return Ok(Exit::Ok);
        }
    }
    let cfg = Config::load(&paths.config)?;
    cfg.report_unknown(&mut std::collections::BTreeSet::new());

    if cli.probe {
        return run_probe(&paths, &cfg, true);
    }
    if cli.status {
        return run_status(&paths, &cfg, false);
    }

    let Some(cmd) = cli.command else {
        let handoff = build_launch_handoff(cli.scope_dir, cli.uri.as_deref())?;
        return run_palette(&paths, &cfg, cli.background, handoff);
    };

    match cmd {
        Command::Query {
            text,
            limit,
            kind,
            root,
            offset,
            sort,
            show_hidden,
            include_offline,
            long,
            json,
            null,
        } => {
            let sort = parse_sort(&sort)?;
            let empty = text.trim().is_empty();
            if empty {
                if json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&empty_response(offset)).unwrap_or_default()
                    );
                }
                return Ok(Exit::Ok);
            }
            let conn = open_readonly(&paths.db, cfg.busy_timeout_ms)?;
            let mut access = platform_filter();
            let mut ctx = QueryContext {
                access: Some(&mut access),
                ..Default::default()
            };
            let resp = query_with(
                &conn,
                &text,
                &QueryFilter {
                    limit: if limit == 0 { cfg.max_results } else { limit },
                    offset,
                    kind,
                    root,
                    show_hidden: show_hidden || cfg.show_hidden,
                    include_offline,
                    sort,
                },
                &mut ctx,
            )?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&resp).unwrap_or_default()
                );
            } else if null {
                use std::io::Write;
                let mut out = std::io::stdout().lock();
                for row in &resp.results {
                    let _ = out.write_all(row.path.as_bytes());
                    let _ = out.write_all(&[0]);
                }
            } else {
                for row in &resp.results {
                    println!("{}", format_text_row(row, long));
                }
                if resp.more {
                    eprintln!(
                        "tachyon: more matches exist (use --offset {})",
                        resp.offset + resp.results.len()
                    );
                }
            }
            // The answer above is already out. A stale index also asks the indexer to catch up,
            // so the next query is fresh; the request is a file touch and never blocks.
            if resp.stale && tachyon_core::refresh::request(&paths.db) && !json && !null {
                eprintln!("tachyon: index may be behind; asked the indexer to catch up");
            }
            // Exit 7 is "no matches", not a failure (see `Exit::NoMatch`).
            if resp.results.is_empty() {
                return Ok(Exit::NoMatch);
            }
            Ok(Exit::Ok)
        }
        Command::Open { target } => {
            let p = resolve_target_path(&paths.db, cfg.busy_timeout_ms, &target)?;
            execute_verb(Verb::Open, &p)?;
            Ok(Exit::Ok)
        }
        Command::Reveal { target } => {
            let p = resolve_target_path(&paths.db, cfg.busy_timeout_ms, &target)?;
            execute_verb(Verb::Reveal, &p)?;
            Ok(Exit::Ok)
        }
        Command::Runas { target } => {
            let p = resolve_target_path(&paths.db, cfg.busy_timeout_ms, &target)?;
            execute_verb(Verb::RunAsAdmin, &p)?;
            Ok(Exit::Ok)
        }
        Command::Copy { target, file } => {
            let p = resolve_target_path(&paths.db, cfg.busy_timeout_ms, &target)?;
            execute_verb(if file { Verb::CopyFile } else { Verb::CopyPath }, &p)?;
            Ok(Exit::Ok)
        }
        Command::OpenWith { target, handler } => {
            let p = resolve_target_path(&paths.db, cfg.busy_timeout_ms, &target)?;
            match handler {
                Some(h) => actions::invoke_open_with(&p, &h)?,
                None => {
                    for h in actions::list_open_with(&p)? {
                        println!("{}", h.ui_name);
                    }
                }
            }
            Ok(Exit::Ok)
        }
        Command::Status { probe, json } => {
            if probe {
                run_probe(&paths, &cfg, json)
            } else {
                run_status(&paths, &cfg, json)
            }
        }
        Command::Index {
            volume,
            walk,
            rebuild,
            once: _,
            follow_links,
            limit,
            excludes,
        } => {
            let mut conn = open_writer(&paths.db, cfg.busy_timeout_ms)?;
            tachyon_idx::migrate::ensure_fts_names(&mut conn)?;
            tachyon_idx::migrate::ensure_fts_keyed(&mut conn)?;
            let mut merged_excludes = cfg.excludes.clone();
            merged_excludes.extend(excludes);
            if let Some(root) = walk {
                let report = walk_directory(
                    &mut conn,
                    &root,
                    &WalkOptions {
                        excludes: merged_excludes,
                        default_excludes: cfg.default_excludes,
                        follow_links: follow_links || cfg.follow_links,
                        limit,
                        rebuild,
                    },
                    Utc::now().timestamp(),
                )?;
                println!("indexed {} entries (mode=walk)", report.inserted);
                Ok(Exit::Ok)
            } else if let Some(vol) = volume {
                let vol = tachyon_idx::volumes::normalize_mount(&vol);
                if !cfg!(windows) {
                    return Err(Error::Unsupported(
                        "USN journal indexing requires Windows".to_string(),
                    ));
                }
                if probe_volume_usn(&vol) != Some(true) {
                    validate_usn_filesystem("unknown")?;
                }
                #[cfg(windows)]
                {
                    drop(conn);
                    tachyon_idx::usn_live::index_volume_once(&paths.db, &cfg, &vol)?;
                    println!("usn index up to date for {vol}");
                }
                Ok(Exit::Ok)
            } else {
                Err(Error::Cli(
                    "specify either --walk <DIR> or --volume <DRIVE>".to_string(),
                ))
            }
        }
        Command::Service { action } => {
            let act = match action.to_ascii_lowercase().as_str() {
                "install" => ServiceAction::Install,
                "remove" => ServiceAction::Remove,
                "start" => ServiceAction::Start,
                "stop" => ServiceAction::Stop,
                other => return Err(Error::Cli(format!("unknown service action: {other}"))),
            };
            #[cfg(windows)]
            {
                use tachyon_idx::service::apply_service_action;
                let mut mgr = tachyon_idx::service::WindowsScmManager {
                    home: Some(paths.home.clone()),
                };
                let conn = open_writer(&paths.db, cfg.busy_timeout_ms)?;
                // The service host is `tachyon-idx.exe`, installed next to this binary.
                let exe = std::env::current_exe()
                    .map(|p| p.with_file_name("tachyon-idx.exe").display().to_string())
                    .unwrap_or_else(|_| "tachyon-idx.exe".to_string());
                apply_service_action(&mut mgr, act, &exe, Some(&conn), Utc::now().timestamp())?;
                println!("service {action} ok");
                Ok(Exit::Ok)
            }
            #[cfg(not(windows))]
            {
                let _ = act;
                Err(Error::Unsupported(
                    "Windows service control is not available on this OS".to_string(),
                ))
            }
        }
        Command::Wipe { yes } => {
            let report = wipe_database(&paths.db, yes)?;
            println!(
                "wiped {} bytes from {}. {}",
                report.removed_bytes,
                paths.db.display(),
                report.rebuild_estimate_note
            );
            if report.removed_ui_ledger {
                println!(
                    "also removed {} (launch counts, query history and pins)",
                    paths.ui_db.display()
                );
            }
            Ok(Exit::Ok)
        }
        Command::Why { path, json } => {
            let conn = open_readonly(&paths.db, cfg.busy_timeout_ms).ok();
            let mut access = platform_filter();
            let report = tachyon_core::why::why(conn.as_ref(), &cfg, &path, &mut access)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).unwrap_or_default()
                );
            } else {
                print!("{}", report.render());
            }
            Ok(if report.findable {
                Exit::Ok
            } else {
                Exit::NotFound
            })
        }
        Command::Hotkey { action, combo } => match (action.to_ascii_lowercase().as_str(), combo) {
            ("set", Some(combo)) => {
                let binding = hotkey::parse(&combo)?;
                tachyon_core::config::write_string_key(&paths.config, "hotkey", &binding.label)?;
                println!(
                    "hotkey set to {} in {} (the palette picks it up the next time it opens)",
                    binding.label,
                    paths.config.display()
                );
                Ok(Exit::Ok)
            }
            ("set", None) => Err(Error::Cli("hotkey set needs a combo".to_string())),
            ("show", _) => {
                let binding = hotkey::parse(&cfg.hotkey)?;
                println!("{}", binding.label);
                Ok(Exit::Ok)
            }
            (other, _) => Err(Error::Cli(format!(
                "unknown hotkey action '{other}' (set or show)"
            ))),
        },
        Command::Autostart { action } => {
            let act = autostart::AutostartAction::parse(&action).ok_or_else(|| {
                Error::Cli(format!(
                    "unknown autostart action '{action}' (enable, disable or status)"
                ))
            })?;
            let msg = autostart::run_platform(act)?;
            match act {
                autostart::AutostartAction::Enable => {
                    tachyon_core::config::write_bool_key(&paths.config, "autostart", true)?;
                }
                autostart::AutostartAction::Disable => {
                    tachyon_core::config::write_bool_key(&paths.config, "autostart", false)?;
                }
                autostart::AutostartAction::Status => {}
            }
            println!("{msg}");
            Ok(Exit::Ok)
        }
        Command::Probe { json } => run_probe(&paths, &cfg, json || true),
        Command::Update {
            check,
            install,
            json,
            dismiss,
            set_policy,
        } => run_update(&paths, &cfg, check, install, json, dismiss, set_policy),
        Command::Integration { target, action } => {
            let t = integration::IntegrationTarget::parse(&target).ok_or_else(|| {
                Error::Cli(format!(
                    "unknown integration target '{target}' (context-menu, default-app, or win-search)"
                ))
            })?;
            let a = integration::IntegrationAction::parse(&action).ok_or_else(|| {
                Error::Cli(format!(
                    "unknown integration action '{action}' (enable, disable, or status)"
                ))
            })?;
            let msg = integration::run_command(&paths.config, &cfg, t, a)?;
            println!("{msg}");
            Ok(Exit::Ok)
        }
    }
}

fn build_launch_handoff(
    scope_dir: Option<String>,
    uri: Option<&str>,
) -> Result<integration::LaunchHandoff> {
    let mut handoff = integration::LaunchHandoff::default();
    if let Some(raw_uri) = uri {
        let parsed = tachyon_core::search_uri::parse(raw_uri)
            .ok_or_else(|| Error::Cli(format!("invalid search URI: {raw_uri}")))?;
        handoff.scope = parsed.scope;
        handoff.query = parsed.query;
    }
    if let Some(dir) = scope_dir {
        let trimmed = dir.trim().trim_end_matches('"');
        if !trimmed.is_empty() {
            handoff.scope = Some(trimmed.to_string());
        }
    }
    if let Some(scope) = handoff.scope.as_mut() {
        let cleaned = scope.trim().trim_end_matches('"').to_string();
        if cleaned.is_empty() {
            handoff.scope = None;
        } else {
            *scope = cleaned;
        }
    }
    Ok(handoff)
}

#[cfg(windows)]
fn run_palette(
    paths: &Paths,
    _cfg: &Config,
    background: bool,
    handoff: integration::LaunchHandoff,
) -> Result<Exit> {
    let cache = tachyon_core::config::ConfigCache::load(&paths.config)?;
    window::run(paths.clone(), cache, background, handoff)?;
    Ok(Exit::Ok)
}

/// The palette window is Windows only (baseline D3); the CLI verbs work everywhere.
#[cfg(not(windows))]
fn run_palette(
    _paths: &Paths,
    _cfg: &Config,
    _background: bool,
    _handoff: integration::LaunchHandoff,
) -> Result<Exit> {
    Err(Error::Unsupported(
        "the palette window requires Windows; use `tachyon query` here".to_string(),
    ))
}

fn parse_sort(raw: &str) -> Result<SortKey> {
    match raw.to_ascii_lowercase().as_str() {
        "rank" => Ok(SortKey::Rank),
        "size" => Ok(SortKey::Size),
        "date" => Ok(SortKey::Date),
        "name" => Ok(SortKey::Name),
        other => Err(Error::Cli(format!(
            "unknown --sort '{other}' (rank, size, date or name)"
        ))),
    }
}

fn empty_response(offset: usize) -> QueryResponse {
    QueryResponse {
        stale: false,
        results: Vec::new(),
        offset,
        more: false,
        total_hint: Some(0),
        sizes_partial: false,
        filtered_by_access: 0,
    }
}

/// `[kind] path`, or with `long` a size and a UTC date column in front.
pub fn format_text_row(row: &tachyon_core::query::QueryResultRow, long: bool) -> String {
    if !long {
        return format!("[{}] {}", row.kind, row.path);
    }
    let size = row.size.map_or_else(|| "-".to_string(), human_size);
    let date = row
        .mtime
        .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
        .map_or_else(
            || "-".to_string(),
            |d| d.format("%Y-%m-%d %H:%M").to_string(),
        );
    format!("{size:>9} {date:>16} [{}] {}", row.kind, row.path)
}

pub fn human_size(bytes: i64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut v = bytes as f64 / 1024.0;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    format!("{v:.1} {}", UNITS[unit])
}

fn resolve_target_path(db: &Path, busy_ms: u64, target: &str) -> Result<PathBuf> {
    if let Some((vol_str, frn_str)) = target.split_once(':') {
        if let (Ok(vol), Ok(frn)) = (vol_str.parse::<i64>(), frn_str.parse::<i64>()) {
            if vol > 0 {
                let conn = open_readonly(db, busy_ms)?;
                let path = tachyon_core::db::fts_path(&conn, vol, frn)?;
                if let Some(p) = path {
                    return Ok(PathBuf::from(p));
                }
                return Err(Error::NotFound(format!(
                    "row {vol}:{frn} not found in index"
                )));
            }
        }
    }
    Ok(PathBuf::from(target))
}

fn run_status(paths: &Paths, cfg: &Config, json: bool) -> Result<Exit> {
    let usn_avail = probe_volume_usn("C:\\");
    let doc = build_probe_doc(&paths.db, cfg.busy_timeout_ms, usn_avail);
    let vols = if let Ok(conn) = open_readonly(&paths.db, cfg.busy_timeout_ms) {
        list_volumes(&conn).unwrap_or_default()
    } else {
        Vec::new()
    };
    if json {
        let payload = serde_json::json!({
            "probe": doc,
            "volumes": vols.iter().map(|v| serde_json::json!({
                "id": v.id,
                "mount": v.mount,
                "mode": v.mode,
                "state": v.state,
                "next_usn": v.next_usn,
            })).collect::<Vec<_>>(),
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).unwrap_or_default()
        );
    } else {
        println!(
            "tachyon: files={} stale={} usn_available={:?} hotkey={}",
            doc.indexed_files, doc.stale, doc.modes.usn.available, cfg.hotkey
        );
    }
    Ok(Exit::Ok)
}

fn run_probe(paths: &Paths, cfg: &Config, json: bool) -> Result<Exit> {
    let usn_avail = probe_volume_usn("C:\\");
    let doc = build_probe_doc(&paths.db, cfg.busy_timeout_ms, usn_avail);
    let exit = status_probe_exit(&doc);
    if json {
        println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
    } else {
        println!(
            "tachyon: v={} files={} stale={}",
            doc.v, doc.indexed_files, doc.stale
        );
    }
    Ok(exit)
}

fn run_update(
    paths: &Paths,
    cfg: &Config,
    check: bool,
    install: bool,
    json: bool,
    dismiss: bool,
    set_policy: Option<String>,
) -> Result<Exit> {
    let mut effective_policy = cfg.update_check;
    if let Some(raw_policy) = set_policy {
        let mode = tachyon_core::update::UpdateCheckMode::parse(&raw_policy).ok_or_else(|| {
            Error::Cli(format!(
                "unknown update policy '{raw_policy}' (off, daily, or weekly)"
            ))
        })?;
        tachyon_core::config::write_string_key(&paths.config, "update_check", mode.as_str())?;
        effective_policy = mode;
        if !check && !install && !dismiss {
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "policy": mode.as_str(),
                        "config": paths.config.display().to_string(),
                    })
                );
            } else {
                println!(
                    "update_check set to {} in {}",
                    mode.as_str(),
                    paths.config.display()
                );
            }
            return Ok(Exit::Ok);
        }
        if !json {
            println!(
                "update_check set to {} in {}",
                mode.as_str(),
                paths.config.display()
            );
        }
    }

    let mut check_outcome = None;
    if check || !dismiss {
        let outcome = update_check::run_manual_check(&paths.ui_db)?;
        if !dismiss {
            let installer_launched = install && outcome.latest > outcome.current;
            if installer_launched {
                let version = outcome.latest;
                update_check::install_update(version, |phase| {
                    let action = match phase {
                        UpdateInstallPhase::Downloading => "Downloading",
                        UpdateInstallPhase::Verifying => "Verifying",
                        UpdateInstallPhase::Installing => "Installing",
                        UpdateInstallPhase::Idle | UpdateInstallPhase::Error(_) => return,
                    };
                    eprintln!("{action} v{version}…");
                })?;
            }
            if json {
                let mut payload = serde_json::json!({
                    "current": outcome.current.to_string(),
                    "latest": outcome.latest.to_string(),
                    "update_available": outcome.available.is_some() || installer_launched,
                    "release_url": outcome.release_url,
                    "policy": effective_policy.as_str(),
                });
                if install {
                    payload["installer_launched"] = serde_json::json!(installer_launched);
                }
                println!(
                    "{}",
                    serde_json::to_string_pretty(&payload).unwrap_or_default()
                );
            } else if installer_launched {
                println!("Launched installer for v{}", outcome.latest);
            } else if let Some(avail) = outcome.available {
                println!(
                    "update available: v{} (current v{}) - {}",
                    avail.version, outcome.current, avail.release_url
                );
            } else if outcome.latest > outcome.current {
                println!(
                    "v{} is available (current v{}, dismissed) - {}",
                    outcome.latest, outcome.current, outcome.release_url
                );
            } else {
                println!("tachyon v{} is up to date", outcome.current);
            }
            return Ok(Exit::Ok);
        }
        check_outcome = Some(outcome);
    }

    if dismiss {
        let ledger = tachyon_core::ui_db::UiLedger::open(&paths.ui_db)?;
        let st = ledger.read_update_state()?;
        let current = tachyon_core::update::current_version();
        let dismissed = match tachyon_core::update::available_update(current, &st) {
            Some(avail) => {
                let ver = avail.version.to_string();
                ledger.dismiss_update_version(&ver)?;
                Some(ver)
            }
            None => None,
        };
        if json {
            let mut payload = serde_json::json!({
                "dismissed": dismissed,
                "policy": effective_policy.as_str(),
            });
            if let Some(outcome) = check_outcome {
                payload["current"] = serde_json::json!(outcome.current.to_string());
                payload["latest"] = serde_json::json!(outcome.latest.to_string());
                payload["update_available"] = serde_json::json!(false);
                payload["release_url"] = serde_json::json!(outcome.release_url);
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&payload).unwrap_or_default()
            );
        } else {
            if let Some(outcome) = check_outcome {
                if outcome.latest > outcome.current {
                    println!(
                        "latest release: v{} (current v{}) - {}",
                        outcome.latest, outcome.current, outcome.release_url
                    );
                } else {
                    println!("tachyon v{} is up to date", outcome.current);
                }
            }
            if let Some(ver) = dismissed {
                println!("dismissed update notice for v{ver}");
            } else {
                println!("no pending update notice to dismiss");
            }
        }
    }

    Ok(Exit::Ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_sizes() {
        assert_eq!(human_size(10), "10 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(5 << 30), "5.0 GB");
    }

    #[test]
    fn sort_names_parse() {
        assert_eq!(parse_sort("SIZE").unwrap(), SortKey::Size);
        assert!(parse_sort("x").is_err());
    }

    #[test]
    fn malformed_config_requests_one_dialog_for_palette_launches() {
        use std::ffi::OsStr;

        let dir = std::env::temp_dir().join(format!("tachyon-bad-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("tachyon.toml"), "autostart = [").unwrap();

        for (args, expected_dialogs) in [
            (&["--background"][..], 1),
            (&["--probe"][..], 0),
            (&["--status"][..], 0),
            (&["status"][..], 0),
        ] {
            let argv = [OsStr::new("tachyon"), OsStr::new("--home"), dir.as_os_str()];
            let cli =
                Cli::try_parse_from(argv.into_iter().chain(args.iter().map(OsStr::new))).unwrap();
            let mut dialogs = Vec::new();
            let code = run_with_error_dialog(cli, |error| dialogs.push(error.to_string()));
            assert_eq!(code, Exit::Cli.code(), "{args:?}");
            assert_eq!(dialogs.len(), expected_dialogs, "{args:?}");
            assert!(dialogs
                .iter()
                .all(|msg| msg.starts_with("cli: invalid config")));
        }

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn build_launch_handoff_parses_uri_and_overrides_scope_with_in() {
        let h = build_launch_handoff(
            None,
            Some("search-ms:crumb=System.Generic.String%3Anotes&crumb=location:C%3A%5CDocs"),
        )
        .unwrap();
        assert_eq!(h.query.as_deref(), Some("notes"));
        assert_eq!(h.scope.as_deref(), Some(r"C:\Docs"));

        let overridden = build_launch_handoff(
            Some(r"D:\Work".to_string()),
            Some("tachyon://search?q=readme&in=C%3A%5CDocs"),
        )
        .unwrap();
        assert_eq!(overridden.query.as_deref(), Some("readme"));
        assert_eq!(overridden.scope.as_deref(), Some(r"D:\Work"));

        let err = build_launch_handoff(None, Some("https://example.com")).unwrap_err();
        assert_eq!(err.exit(), Exit::Cli);
    }

    #[test]
    fn build_launch_handoff_strips_stray_trailing_quote_on_drive_root() {
        let h = build_launch_handoff(Some("C:\"".to_string()), None).unwrap();
        assert_eq!(h.scope.as_deref(), Some("C:"));

        let h2 = build_launch_handoff(Some("D:\\Work\"".to_string()), None).unwrap();
        assert_eq!(h2.scope.as_deref(), Some(r"D:\Work"));
    }
}
