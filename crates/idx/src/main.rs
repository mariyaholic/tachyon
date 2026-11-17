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
    let paths = Paths::resolve(&env)?;
    paths.ensure_dirs()?;
    let cfg = Config::load(&paths.config)?;
    cfg.report_unknown(&mut std::collections::BTreeSet::new());
    let mut conn = open_writer(&paths.db, cfg.busy_timeout_ms)?;

    match cli.command {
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
                if !cfg!(windows) {
                    return Err(Error::Unsupported(
                        "USN journal indexing requires Windows".to_string(),
                    ));
                }
                if probe_volume_usn(&vol) != Some(true) {
                    validate_usn_filesystem("unknown")?;
                }
                println!("usn probe ready for {vol}");
                Ok(())
            } else {
                Err(Error::Cli(
                    "specify either --walk <DIR> or --volume <DRIVE>".to_string(),
                ))
            }
        }
    }
}
