//! Machine-readable probe document (`tachyon-m0.md` §5.2) and exit logic.

use rusqlite::Connection;
use serde::Serialize;
use std::path::Path;

use crate::db::{list_volumes, open_readonly};
use crate::exit::Exit;

#[derive(Debug, Clone, Serialize)]
pub struct ModeAvailability {
    pub needs: &'static str,
    pub available: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProbeModes {
    pub usn: ModeAvailability,
    pub walk: ModeAvailability,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProbeBudgets {
    pub palette_mb: u64,
    pub index_1m_s: u64,
    pub query_ms: u64,
    pub idle_cpu_pct: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProbeMeasured {
    pub index_1m_s: Option<f64>,
    pub query_ms: Option<f64>,
    pub palette_mb: Option<f64>,
    pub at: Option<String>,
    pub method: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProbeDocument {
    pub v: u32,
    pub app: &'static str,
    pub version: &'static str,
    pub class: [&'static str; 2],
    pub features: [&'static str; 8],
    pub modes: ProbeModes,
    pub budgets: ProbeBudgets,
    pub measured: ProbeMeasured,
    pub indexed_files: i64,
    pub stale: bool,
}

pub fn build_probe_doc(
    db_path: &Path,
    busy_timeout_ms: u64,
    usn_available: Option<bool>,
) -> ProbeDocument {
    let mut indexed_files = 0i64;
    let mut stale = true;

    if let Ok(conn) = open_readonly(db_path, busy_timeout_ms) {
        if let Ok((count, is_stale)) = read_ledger_health(&conn) {
            indexed_files = count;
            stale = is_stale;
        }
    }

    ProbeDocument {
        v: 1,
        app: "tachyon",
        version: "0.1.0",
        class: ["resident", "ui"],
        features: [
            "usn",
            "walk",
            "fts-trigram",
            "hotkey",
            "tray",
            "open",
            "reveal",
            "service",
        ],
        modes: ProbeModes {
            usn: ModeAvailability {
                needs: "elevated install",
                available: usn_available,
            },
            walk: ModeAvailability {
                needs: "none",
                available: Some(true),
            },
        },
        budgets: ProbeBudgets {
            palette_mb: 30,
            index_1m_s: 8,
            query_ms: 20,
            idle_cpu_pct: 0.0,
        },
        measured: ProbeMeasured {
            index_1m_s: None,
            query_ms: None,
            palette_mb: None,
            at: None,
            method: "scripts/measure.ps1",
        },
        indexed_files,
        stale,
    }
}

fn read_ledger_health(conn: &Connection) -> crate::exit::Result<(i64, bool)> {
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM tachyon_files", [], |r| r.get(0))?;
    let vols = list_volumes(conn)?;
    let stale = vols.is_empty() || vols.iter().any(|v| v.state != "idle");
    Ok((count, stale))
}

pub fn status_probe_exit(doc: &ProbeDocument) -> Exit {
    if !doc.stale && doc.indexed_files >= 0 {
        Exit::Ok
    } else {
        Exit::NotFound
    }
}
