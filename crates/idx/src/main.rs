use chrono::Utc;
use clap::{Parser, Subcommand};
use std::path::PathBuf;

use tachyon_core::config::Config;
use tachyon_core::db::open_writer;
use tachyon_core::exit::Error;
use tachyon_core::paths::{PathEnvironment, Paths};
use tachyon_idx::usn::{probe_volume_usn, validate_usn_filesystem};
use tachyon_idx::walk::{walk_directory, WalkOptions};

#[derive(Debug, Parser)]
#[command(
    name = "tachyon-idx",
    version,
    about = "Tachyon background volume indexer"
)]
struct IdxCli {
    #[command(subcommand)]
    command: IdxCommand,
}

#[derive(Debug, Subcommand)]
enum IdxCommand {
    /// Run one indexing pass over a directory (--walk) or check a volume (--volume)
    Index {
        #[arg(long)]
        volume: Option<String>,
        #[arg(long)]
        walk: Option<PathBuf>,
        #[arg(long)]
        rebuild: bool,
        #[arg(long)]
        follow_links: bool,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long = "exclude")]
        excludes: Vec<String>,
    },
    /// Run the indexer in this console until Ctrl+C: every NTFS drive in USN mode, configured
    /// roots in walk mode, with drive arrival and removal handling
    Run,
    /// Service entry point; started by the service control manager (`tachyon service install`)
    ServiceRun {
        /// Data folder of the user who installed the service (`tachyon service install` sets
        /// it). Without it the service would resolve its own profile's folder.
        #[arg(long)]
        home: Option<PathBuf>,
    },
}

fn main() {
    let cli = IdxCli::parse();
    let code = match run(cli) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("tachyon-idx: {err}");
            err.exit().code()
        }
    };
    std::process::exit(code);
}

fn run(cli: IdxCli) -> tachyon_core::exit::Result<()> {
    let env = PathEnvironment::capture();
    let paths = match &cli.command {
        IdxCommand::ServiceRun { home: Some(h) } => Paths::from_home(h.clone()),
        _ => Paths::resolve(&env)?,
    };
    paths.ensure_dirs()?;
    let cfg = Config::load(&paths.config)?;
    cfg.report_unknown(&mut std::collections::BTreeSet::new());
    if let IdxCommand::ServiceRun { .. } = cli.command {
        return service_run(&paths.db, &cfg);
    }
    if let IdxCommand::Run = cli.command {
        return run_foreground(&paths.db, &cfg);
    }
    let mut conn = open_writer(&paths.db, cfg.busy_timeout_ms)?;
    tachyon_idx::migrate::ensure_fts_names(&mut conn)?;
    tachyon_idx::migrate::ensure_fts_keyed(&mut conn)?;

    match cli.command {
        IdxCommand::Run | IdxCommand::ServiceRun { .. } => unreachable!("handled above"),
        IdxCommand::Index {
            volume,
            walk,
            rebuild,
            follow_links,
            limit,
            excludes,
        } => {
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
                println!(
                    "walk indexed {} entries on volume #{} (skipped reparse={}, excluded={}, cycle={})",
                    report.inserted,
                    report.volume_id,
                    report.skipped_reparse,
                    report.skipped_excluded,
                    report.stopped_cycle
                );
                Ok(())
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
                index_volume(&paths.db, &cfg, &vol)?;
                println!("usn index up to date for {vol}");
                Ok(())
            } else {
                Err(Error::Cli(
                    "specify either --walk <DIR> or --volume <DRIVE>".to_string(),
                ))
            }
        }
    }
}

#[cfg(windows)]
fn index_volume(db: &std::path::Path, cfg: &Config, vol: &str) -> tachyon_core::exit::Result<()> {
    tachyon_idx::usn_live::index_volume_once(db, cfg, vol)
}

#[cfg(not(windows))]
fn index_volume(
    _db: &std::path::Path,
    _cfg: &Config,
    _vol: &str,
) -> tachyon_core::exit::Result<()> {
    Err(Error::Unsupported(
        "USN journal indexing requires Windows".to_string(),
    ))
}

#[cfg(windows)]
fn service_run(db: &std::path::Path, cfg: &Config) -> tachyon_core::exit::Result<()> {
    tachyon_idx::service::run_service_dispatcher(db.to_path_buf(), cfg.clone())
}

#[cfg(not(windows))]
fn service_run(_db: &std::path::Path, _cfg: &Config) -> tachyon_core::exit::Result<()> {
    Err(Error::Unsupported(
        "the indexer service requires Windows".to_string(),
    ))
}

/// Foreground supervisor. A second console signal is not handled; closing the console ends it.
fn run_foreground(db: &std::path::Path, cfg: &Config) -> tachyon_core::exit::Result<()> {
    use std::sync::Arc;
    use tachyon_idx::supervisor::{
        default_worker, lock_single_indexer, run, RealPlatform, StopSignal, DRIVE_POLL,
    };

    let _lock = lock_single_indexer()?;
    let stop = StopSignal::new();
    let worker = default_worker(db, cfg);
    run(db, cfg, Arc::new(RealPlatform), worker, &stop, DRIVE_POLL)
}
