//! Programs and shortcuts (F03): Start Menu shortcuts and executables on `PATH`.
//!
//! The palette loads the program list once per show from the index with a root-filtered lookup,
//! so no resident table grows. A hit counts as a program when its extension is one of
//! [`PROGRAM_EXTS`] and its path is under a program root.

use std::ffi::OsString;

use rusqlite::{params, Connection, OptionalExtension};

use crate::db::{list_volumes, map_sqlite_err, VolumeRow};
use crate::exit::Result;
use crate::fold;
use crate::paths::join_child_path;
use crate::query::{MatchKind, QueryResultRow};

pub const PROGRAM_EXTS: [&str; 5] = ["lnk", "exe", "appref-ms", "bat", "cmd"];

/// Hard cap on program rows loaded per show.
pub const MAX_PROGRAMS: usize = 5_000;

/// Environment inputs for [`roots`].
#[derive(Debug, Clone, Default)]
pub struct ProgramEnv {
    pub program_data: Option<OsString>,
    pub app_data: Option<OsString>,
    pub path: Option<OsString>,
}

impl ProgramEnv {
    pub fn capture() -> Self {
        Self {
            program_data: std::env::var_os("ProgramData"),
            app_data: std::env::var_os("APPDATA"),
            path: std::env::var_os("PATH"),
        }
    }
}

/// A program root: the directory and whether it is searched recursively (Start Menu) or one
/// level deep (`PATH`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramRoot {
    /// Folded path without a trailing separator.
    pub key: String,
    pub recursive: bool,
}

pub fn roots(env: &ProgramEnv) -> Vec<ProgramRoot> {
    let mut out: Vec<ProgramRoot> = Vec::new();
    let mut push = |raw: String, recursive: bool| {
        let key = fold::key(raw.trim_end_matches(['\\', '/']));
        if key.is_empty() {
            return;
        }
        if let Some(existing) = out.iter_mut().find(|r| r.key == key) {
            existing.recursive |= recursive;
        } else {
            out.push(ProgramRoot { key, recursive });
        }
    };
    let start = r"Microsoft\Windows\Start Menu\Programs";
    for base in [&env.program_data, &env.app_data].into_iter().flatten() {
        push(format!("{}\\{start}", base.to_string_lossy()), true);
    }
    if let Some(path) = &env.path {
        for dir in std::env::split_paths(path) {
            push(dir.to_string_lossy().into_owned(), false);
        }
    }
    out
}

pub fn has_program_ext(name_key: &str) -> bool {
    name_key
        .rsplit_once('.')
        .is_some_and(|(_, ext)| PROGRAM_EXTS.contains(&ext))
}

fn norm(path_key: &str) -> String {
    path_key.replace('/', "\\")
}

/// True when `path_key` (folded) is a program: right extension and under a program root. PATH
/// roots match direct children only.
pub fn is_program(path_key: &str, roots: &[ProgramRoot]) -> bool {
    let p = norm(path_key);
    let Some((dir, name)) = p.rsplit_once('\\') else {
        return false;
    };
    if !has_program_ext(name) {
        return false;
    }
    roots.iter().any(|r| {
        let root = norm(&r.key);
        if r.recursive {
            dir == root || dir.starts_with(&format!("{root}\\"))
        } else {
            dir == root
        }
    })
}

/// Loads program rows from the index for `roots`.
pub fn load_programs(conn: &Connection, roots: &[ProgramRoot]) -> Result<Vec<QueryResultRow>> {
    let volumes = list_volumes(conn)?;
    let mut out = Vec::new();
    for root in roots {
        let Some((vol, comps)) = locate(&volumes, &root.key) else {
            continue;
        };
        let Some(dir_frn) = find_dir(conn, vol, &comps)? else {
            continue;
        };
        let dir_path = format!(
            "{}{}",
            vol.mount.trim_end_matches(['\\', '/']),
            comps.iter().map(|c| format!("\\{c}")).collect::<String>()
        );
        collect(conn, vol, dir_frn, &dir_path, root.recursive, &mut out)?;
        if out.len() >= MAX_PROGRAMS {
            break;
        }
    }
    Ok(out)
}

/// Picks the volume whose mount prefixes `root_key` and returns the components below it. The
/// components are folded; the walk matches them with `tachyon_fold`.
fn locate<'a>(volumes: &'a [VolumeRow], root_key: &str) -> Option<(&'a VolumeRow, Vec<String>)> {
    let root = norm(root_key);
    let mut best: Option<(&VolumeRow, usize)> = None;
    for v in volumes {
        let mount = norm(&fold::key(v.mount.trim_end_matches(['\\', '/'])));
        let under = root == mount || root.starts_with(&format!("{mount}\\"));
        if under && best.is_none_or(|(_, len)| mount.len() > len) {
            best = Some((v, mount.len()));
        }
    }
    let (vol, len) = best?;
    let rest = &root[len..];
    let comps = rest
        .split('\\')
        .filter(|c| !c.is_empty())
        .map(str::to_string)
        .collect();
    Some((vol, comps))
}

fn find_dir(conn: &Connection, vol: &VolumeRow, comps: &[String]) -> Result<Option<i64>> {
    let mut cur = vol.root_frn.unwrap_or(0);
    for c in comps {
        let next: Option<i64> = conn
            .query_row(
                "SELECT frn FROM tachyon_files
                 WHERE volume_id = ?1 AND parent_frn = ?2 AND kind = 'dir' AND tachyon_fold(name) = ?3
                 LIMIT 1",
                params![vol.id, cur, c],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_sqlite_err)?;
        match next {
            Some(f) => cur = f,
            None => return Ok(None),
        }
    }
    Ok(Some(cur))
}

fn collect(
    conn: &Connection,
    vol: &VolumeRow,
    dir_frn: i64,
    dir_path: &str,
    recursive: bool,
    out: &mut Vec<QueryResultRow>,
) -> Result<()> {
    let mut stack = vec![(dir_frn, dir_path.to_string())];
    while let Some((frn, path)) = stack.pop() {
        let mut stmt = conn
            .prepare_cached(
                "SELECT frn, name, kind, size, mtime, attrs FROM tachyon_files
                 WHERE volume_id = ?1 AND parent_frn = ?2",
            )
            .map_err(map_sqlite_err)?;
        let rows = stmt
            .query_map(params![vol.id, frn], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            })
            .map_err(map_sqlite_err)?;
        for row in rows {
            let (cfrn, name, kind, size, mtime, attrs) = row.map_err(map_sqlite_err)?;
            let child = join_child_path(&path, &name);
            if kind == "dir" {
                if recursive {
                    stack.push((cfrn, child));
                }
            } else if has_program_ext(&fold::key(&name)) {
                out.push(QueryResultRow {
                    volume_id: vol.id,
                    frn: cfrn,
                    name,
                    path: child,
                    kind,
                    size,
                    mtime,
                    attrs,
                    match_kind: MatchKind::Literal,
                });
                if out.len() >= MAX_PROGRAMS {
                    return Ok(());
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> ProgramEnv {
        ProgramEnv {
            program_data: Some(OsString::from(r"C:\ProgramData")),
            app_data: Some(OsString::from(r"C:\Users\Me\AppData\Roaming")),
            path: Some(std::env::join_paths(["/usr/bin", "/opt/tools"]).unwrap()),
        }
    }

    #[test]
    fn roots_cover_start_menus_and_path() {
        let r = roots(&env());
        assert_eq!(r.len(), 4);
        assert_eq!(
            r[0].key,
            r"c:\programdata\microsoft\windows\start menu\programs"
        );
        assert!(r[0].recursive && r[1].recursive);
        assert!(!r[2].recursive && !r[3].recursive);
    }

    #[test]
    fn roots_dedupe_and_merge_recursion() {
        let e = ProgramEnv {
            program_data: Some(OsString::from("/x")),
            app_data: None,
            path: Some(std::env::join_paths(["/x/Microsoft/Windows/Start Menu/Programs"]).unwrap()),
        };
        let r = roots(&e);
        assert_eq!(r.len(), 2);
    }

    #[test]
    fn classification_needs_extension_and_root() {
        let r = vec![
            ProgramRoot {
                key: r"c:\sm\programs".to_string(),
                recursive: true,
            },
            ProgramRoot {
                key: r"c:\tools".to_string(),
                recursive: false,
            },
        ];
        assert!(is_program(r"c:\sm\programs\office\word.lnk", &r));
        assert!(is_program(r"c:\tools\git.exe", &r));
        assert!(!is_program(r"c:\tools\sub\git.exe", &r));
        assert!(!is_program(r"c:\tools\readme.txt", &r));
        assert!(!is_program(r"c:\elsewhere\app.exe", &r));
        assert!(is_program("c:/tools/run.cmd", &r));
        assert!(has_program_ext("x.appref-ms"));
        assert!(!has_program_ext("exe"));
    }
}
