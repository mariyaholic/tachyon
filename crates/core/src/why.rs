//! `tachyon why <path>` (F20): runs every visibility check for one path and names the first one
//! that fails.

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use crate::access::{parent_dir, AccessFilter};
use crate::attrs;
use crate::config::Config;
use crate::db::{list_volumes, map_sqlite_err, VolumeRow};
use crate::excludes::Excludes;
use crate::exit::Result;
use crate::fold;
use std::path::Path;

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub name: &'static str,
    pub pass: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct WhyReport {
    pub path: String,
    pub checks: Vec<Check>,
    /// All checks pass: the path can be found with a matching query.
    pub findable: bool,
    /// Detail of the first failing check.
    pub reason: Option<String>,
}

impl WhyReport {
    fn new(path: &str, checks: Vec<Check>) -> Self {
        let reason = checks.iter().find(|c| !c.pass).map(|c| c.detail.clone());
        Self {
            path: path.to_string(),
            findable: reason.is_none(),
            reason,
            checks,
        }
    }

    /// Plain-text rendering: one line per check, then the verdict.
    pub fn render(&self) -> String {
        let mut out = String::new();
        for c in &self.checks {
            out.push_str(&format!(
                "{} {}: {}\n",
                if c.pass { "pass" } else { "FAIL" },
                c.name,
                c.detail
            ));
        }
        match &self.reason {
            None => out.push_str("findable: yes\n"),
            Some(r) => out.push_str(&format!("findable: no ({r})\n")),
        }
        out
    }
}

fn check(name: &'static str, pass: bool, detail: impl Into<String>) -> Check {
    Check {
        name,
        pass,
        detail: detail.into(),
    }
}

fn norm_key(path: &str) -> String {
    fold::key(path.trim_end_matches(['\\', '/'])).replace('/', "\\")
}

/// Volume whose mount is the longest prefix of `path`, with the folded components below it.
fn locate<'a>(volumes: &'a [VolumeRow], path: &str) -> Option<(&'a VolumeRow, Vec<String>)> {
    let p = norm_key(path);
    let mut best: Option<(&VolumeRow, usize)> = None;
    for v in volumes {
        let mount = norm_key(&v.mount);
        let under = p == mount || p.starts_with(&format!("{mount}\\"));
        if under && best.is_none_or(|(_, l)| mount.len() > l) {
            best = Some((v, mount.len()));
        }
    }
    let (vol, len) = best?;
    let comps = p[len..]
        .split('\\')
        .filter(|c| !c.is_empty())
        .map(str::to_string)
        .collect();
    Some((vol, comps))
}

/// `(frn, kind, attrs)` of the entry reached by `comps` below the volume root.
fn find_entry(
    conn: &Connection,
    vol: &VolumeRow,
    comps: &[String],
) -> Result<Option<(i64, String, i64)>> {
    let mut cur = vol.root_frn.unwrap_or(0);
    let mut last = None;
    for c in comps {
        let row: Option<(i64, String, i64)> = conn
            .query_row(
                "SELECT frn, kind, attrs FROM tachyon_files INDEXED BY tachyon_files_parent
                 WHERE volume_id = ?1 AND parent_frn = ?2 AND tachyon_fold(name) = ?3 LIMIT 1",
                params![vol.id, cur, c],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(map_sqlite_err)?;
        match row {
            Some(r) => {
                cur = r.0;
                last = Some(r);
            }
            None => return Ok(None),
        }
    }
    Ok(last)
}

/// Attribute bits straight from the disk, used when the path is not in the index.
#[cfg(windows)]
fn disk_attrs(path: &str) -> Option<i64> {
    use std::os::windows::fs::MetadataExt;
    std::fs::symlink_metadata(path)
        .ok()
        .map(|m| i64::from(m.file_attributes()))
}

#[cfg(not(windows))]
fn disk_attrs(_path: &str) -> Option<i64> {
    None
}

/// Runs the checks. `conn` is `None` when no index database exists yet.
pub fn why(
    conn: Option<&Connection>,
    cfg: &Config,
    path: &str,
    access: &mut dyn AccessFilter,
) -> Result<WhyReport> {
    let volumes = match conn {
        Some(c) => list_volumes(c)?,
        None => Vec::new(),
    };
    let mut checks = Vec::new();
    let located = locate(&volumes, path);

    // 1. inside an indexed root or volume
    let root_ok = located.is_some();
    checks.push(check(
        "indexed root",
        root_ok,
        match &located {
            Some((v, _)) => format!("inside volume {} ({} mode)", v.mount, v.mode),
            None if conn.is_none() => "no index database exists yet; run tachyon index".to_string(),
            None => "no indexed volume or root contains this path".to_string(),
        },
    ));

    // 2. exclude rules
    let rel = located
        .as_ref()
        .map(|(_, comps)| format!("\\{}", comps.join("\\")))
        .unwrap_or_default();
    let name = path
        .trim_end_matches(['\\', '/'])
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("");
    let excl = Excludes::new(cfg.excludes.clone(), cfg.default_excludes);
    checks.push(match excl.check(name, path, &rel) {
        Some(m) => check(
            "exclude rules",
            false,
            format!(
                "matched {} exclude '{}'",
                if m.is_default { "default" } else { "user" },
                m.pattern
            ),
        ),
        None => check("exclude rules", true, "no exclude pattern matches"),
    });

    // Index row, used by the next checks.
    let entry = match (&located, conn) {
        (Some((vol, comps)), Some(c)) if !comps.is_empty() => find_entry(c, vol, comps)?,
        _ => None,
    };
    let attr_bits = entry.as_ref().map(|e| e.2).or_else(|| disk_attrs(path));

    // 3. hidden or system
    checks.push(match attr_bits {
        Some(a) if attrs::is_hidden_or_system(a) && !cfg.show_hidden => check(
            "hidden or system",
            false,
            "hidden or system entry and show_hidden is off (use hidden:yes or set show_hidden = true)",
        ),
        Some(a) if attrs::is_hidden_or_system(a) => {
            check("hidden or system", true, "hidden or system, show_hidden is on")
        }
        Some(_) => check("hidden or system", true, "not hidden or system"),
        None => check("hidden or system", true, "attributes unknown, treated as visible"),
    });

    // 4. cloud placeholder (information: placeholders are findable by name)
    checks.push(match attr_bits {
        Some(a) if attrs::is_cloud_placeholder(a) => check(
            "cloud placeholder",
            true,
            "cloud placeholder: found by name, content is never read or indexed",
        ),
        _ => check("cloud placeholder", true, "not a cloud placeholder"),
    });

    // 5. present in the index
    let is_volume_root = located.as_ref().is_some_and(|(_, c)| c.is_empty());
    checks.push(if is_volume_root {
        check(
            "present in index",
            false,
            "this is a volume root; roots themselves are not rows",
        )
    } else if entry.is_some() {
        check("present in index", true, "row found")
    } else if root_ok {
        check(
            "present in index",
            false,
            "no row for this path (not indexed yet, created since the last scan, or excluded earlier)",
        )
    } else {
        check("present in index", false, "no volume holds this path")
    });

    // 6. volume state
    checks.push(match (&located, conn) {
        (Some((v, _)), Some(c)) => {
            let offline = crate::db::get_meta(c, &format!("volume.{}.offline", v.id))?
                .is_some_and(|x| x == "1");
            if offline {
                check(
                    "volume state",
                    false,
                    format!("volume {} is offline; use --include-offline", v.mount),
                )
            } else if v.state == "idle" {
                check("volume state", true, "idle")
            } else {
                check(
                    "volume state",
                    false,
                    format!("volume {} is {}; results may be missing", v.mount, v.state),
                )
            }
        }
        _ => check("volume state", false, "no volume"),
    });

    // 7. readable by this user
    let parent = parent_dir(path);
    checks.push(if access.can_list(Path::new(parent)) {
        check("readable by you", true, format!("{parent} is listable"))
    } else {
        check(
            "readable by you",
            false,
            format!("you cannot list {parent}, so results from it are hidden from you"),
        )
    });

    Ok(WhyReport::new(path, checks))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{open_writer, upsert_volume};

    struct Allow(bool);
    impl AccessFilter for Allow {
        fn can_list(&mut self, _dir: &Path) -> bool {
            self.0
        }
    }

    fn setup(label: &str) -> (std::path::PathBuf, Connection, i64) {
        let dir = std::env::temp_dir().join(format!("tachyon-why-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let conn = open_writer(&dir.join("sugu.sqlite"), 2000).unwrap();
        let vol = upsert_volume(&conn, r"C:\", Some(1), "usn", Some(1), Some(5), "idle").unwrap();
        for (frn, parent, name, kind, attrs) in [
            (10, 5, "Users", "dir", 0),
            (11, 10, "me", "dir", 0),
            (12, 11, "notes.txt", "file", 0),
            (13, 11, "secret.cfg", "file", 2),
            (14, 11, "cloud.docx", "file", 0x40_0000),
        ] {
            conn.execute(
                "INSERT INTO tachyon_files VALUES (?1,?2,?3,?4,1,?5,1,1,?6)",
                params![vol, frn, parent, name, kind, attrs],
            )
            .unwrap();
        }
        (dir, conn, vol)
    }

    fn failing(r: &WhyReport) -> Vec<&str> {
        r.checks
            .iter()
            .filter(|c| !c.pass)
            .map(|c| c.name)
            .collect()
    }

    #[test]
    fn findable_path_passes_every_check() {
        let (dir, conn, _) = setup("ok");
        let r = why(
            Some(&conn),
            &Config::default(),
            r"C:\Users\me\notes.txt",
            &mut Allow(true),
        )
        .unwrap();
        assert!(r.findable, "{}", r.render());
        assert_eq!(r.checks.len(), 7);
        assert!(r.reason.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hidden_entry_fails_until_show_hidden() {
        let (dir, conn, _) = setup("hidden");
        let path = r"c:\users\ME\secret.cfg";
        let r = why(Some(&conn), &Config::default(), path, &mut Allow(true)).unwrap();
        assert_eq!(failing(&r), vec!["hidden or system"]);
        let cfg = Config {
            show_hidden: true,
            ..Config::default()
        };
        assert!(
            why(Some(&conn), &cfg, path, &mut Allow(true))
                .unwrap()
                .findable
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_and_user_excludes_are_named() {
        let (dir, conn, _) = setup("excl");
        let r = why(
            Some(&conn),
            &Config::default(),
            r"C:\Users\me\node_modules\x.js",
            &mut Allow(true),
        )
        .unwrap();
        assert!(r
            .reason
            .as_deref()
            .unwrap()
            .contains("default exclude 'node_modules'"));
        let cfg = Config {
            excludes: vec!["*.cfg".into()],
            ..Config::default()
        };
        let r = why(
            Some(&conn),
            &cfg,
            r"C:\Users\me\secret.cfg",
            &mut Allow(true),
        )
        .unwrap();
        assert!(r
            .reason
            .as_deref()
            .unwrap()
            .contains("user exclude '*.cfg'"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cloud_placeholder_is_reported_but_findable() {
        let (dir, conn, _) = setup("cloud");
        let r = why(
            Some(&conn),
            &Config::default(),
            r"C:\Users\me\cloud.docx",
            &mut Allow(true),
        )
        .unwrap();
        assert!(r.findable);
        let c = r
            .checks
            .iter()
            .find(|c| c.name == "cloud placeholder")
            .unwrap();
        assert!(c.detail.contains("content is never read"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_root_row_state_and_access_failures() {
        let (dir, conn, vol) = setup("fails");
        let cfg = Config::default();
        let r = why(Some(&conn), &cfg, r"D:\x\y.txt", &mut Allow(true)).unwrap();
        assert!(failing(&r).contains(&"indexed root"));
        assert_eq!(
            r.reason.as_deref(),
            Some("no indexed volume or root contains this path")
        );

        let r = why(
            Some(&conn),
            &cfg,
            r"C:\Users\me\absent.txt",
            &mut Allow(true),
        )
        .unwrap();
        assert_eq!(failing(&r), vec!["present in index"]);

        let r = why(
            Some(&conn),
            &cfg,
            r"C:\Users\me\notes.txt",
            &mut Allow(false),
        )
        .unwrap();
        assert_eq!(failing(&r), vec!["readable by you"]);

        conn.execute(
            "UPDATE tachyon_volumes SET state='stale' WHERE id=?1",
            [vol],
        )
        .unwrap();
        let r = why(
            Some(&conn),
            &cfg,
            r"C:\Users\me\notes.txt",
            &mut Allow(true),
        )
        .unwrap();
        assert_eq!(failing(&r), vec!["volume state"]);
        conn.execute("UPDATE tachyon_volumes SET state='idle' WHERE id=?1", [vol])
            .unwrap();
        crate::db::set_meta(&conn, &format!("volume.{vol}.offline"), "1").unwrap();
        let r = why(
            Some(&conn),
            &cfg,
            r"C:\Users\me\notes.txt",
            &mut Allow(true),
        )
        .unwrap();
        assert!(r.reason.unwrap().contains("offline"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_database_reports_every_dependent_check() {
        let r = why(None, &Config::default(), r"C:\a.txt", &mut Allow(true)).unwrap();
        assert!(!r.findable);
        assert!(r.checks[0].detail.contains("no index database"));
        assert!(r.render().contains("findable: no"));
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["findable"], false);
    }
}
