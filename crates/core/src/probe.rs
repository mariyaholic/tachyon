//! Machine-readable probe document (`tachyon-m0.md` §5.2) and exit logic.

use rusqlite::Connection;
use serde::Serialize;
use std::path::Path;

use crate::db::open_readonly;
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
        version: env!("CARGO_PKG_VERSION"),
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
    let has_volumes: bool =
        conn.query_row("SELECT EXISTS(SELECT 1 FROM tachyon_volumes)", [], |r| {
            r.get(0)
        })?;
    let online_unhealthy: bool = conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM tachyon_volumes v
             WHERE v.state <> 'idle'
               AND NOT EXISTS (
                   SELECT 1 FROM tachyon_meta m
                   WHERE m.key = 'volume.' || v.id || '.offline' AND m.value = '1'
               )
         )",
        [],
        |r| r.get(0),
    )?;
    let stale = !has_volumes || online_unhealthy;
    Ok((count, stale))
}

pub fn status_probe_exit(doc: &ProbeDocument) -> Exit {
    if !doc.stale && doc.indexed_files >= 0 {
        Exit::Ok
    } else {
        Exit::NotFound
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{open_writer, set_meta, upsert_volume};

    #[test]
    fn offline_volume_does_not_fail_probe_health() {
        let dir = std::env::temp_dir().join(format!("tachyon-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("sugu.sqlite");
        {
            let conn = open_writer(&db, 2000).unwrap();
            upsert_volume(&conn, r"C:\", Some(1), "walk", None, Some(1), "idle").unwrap();
            let off =
                upsert_volume(&conn, r"E:\", Some(2), "walk", None, Some(1), "stale").unwrap();
            set_meta(&conn, &format!("volume.{off}.offline"), "1").unwrap();
        }
        let doc = build_probe_doc(&db, 2000, None);
        assert!(!doc.stale);
        assert_eq!(status_probe_exit(&doc), Exit::Ok);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
