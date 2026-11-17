//! Breadth-first directory walk fallback indexer with reparse/cycle safety and ingest exclusions.

use rusqlite::{params, Connection};
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use tachyon_core::db::{map_sqlite_err, upsert_volume};
use tachyon_core::excludes::Excludes;
use tachyon_core::exit::{Error, Result};
use tachyon_core::fold;

pub const WALK_QUEUE_BATCH_LIMIT: usize = 64;

#[derive(Debug, Clone, Default)]
pub struct WalkOptions {
    pub excludes: Vec<String>,
    /// Apply `tachyon_core::excludes::DEFAULT` in addition to `excludes` (F10).
    pub default_excludes: bool,
    pub follow_links: bool,
    pub limit: Option<usize>,
    pub rebuild: bool,
}

#[derive(Debug, Clone)]
pub struct WalkReport {
    pub volume_id: i64,
    pub inserted: usize,
    pub skipped_reparse: usize,
    pub skipped_excluded: usize,
    pub stopped_cycle: usize,
}

pub fn walk_directory(
    conn: &mut Connection,
    root: &Path,
    options: &WalkOptions,
    now: i64,
) -> Result<WalkReport> {
    if !root.exists() {
        return Err(Error::NotFound(format!(
            "walk root does not exist: {}",
            root.display()
        )));
    }

    let mount = root.to_string_lossy().into_owned();
    let volume_id = upsert_volume(conn, &mount, None, "walk", None, Some(1), "indexing")?;

    let tx = conn.transaction().map_err(map_sqlite_err)?;
    if options.rebuild {
        tx.execute("DELETE FROM tachyon_fts WHERE volume_id = ?1", [volume_id])
            .map_err(map_sqlite_err)?;
        tx.execute(
            "DELETE FROM tachyon_files WHERE volume_id = ?1",
            [volume_id],
        )
        .map_err(map_sqlite_err)?;
    }

    let matcher = Excludes::new(options.excludes.clone(), options.default_excludes);
    let mut queue: VecDeque<(PathBuf, i64, i64)> = VecDeque::with_capacity(WALK_QUEUE_BATCH_LIMIT);
    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
    let root_frn = 1i64;
    if let Ok(canon) = std::fs::canonicalize(root) {
        visited_dirs.insert(canon);
    }
    queue.push_back((root.to_path_buf(), root_frn, 0));

    let mut inserted = 0usize;
    let mut skipped_reparse = 0usize;
    let mut skipped_excluded = 0usize;
    let mut stopped_cycle = 0usize;
    let mut total_seen = 0usize;

    while let Some((dir_path, dir_frn, depth)) = queue.pop_front() {
        if let Some(max_items) = options.limit {
            if inserted >= max_items {
                break;
            }
        }
        let Ok(entries) = std::fs::read_dir(&dir_path) else {
            continue;
        };

        for entry in entries.flatten() {
            total_seen += 1;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let path_str = path.to_string_lossy().into_owned();

            let rel = path
                .strip_prefix(root)
                .map(|r| r.to_string_lossy().into_owned())
                .unwrap_or_else(|_| path_str.clone());
            if matcher.is_excluded(&name, &path_str, &rel) {
                skipped_excluded += 1;
                continue;
            }

            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            let is_symlink = meta.file_type().is_symlink() || is_reparse_point(&meta);

            if is_symlink && !options.follow_links {
                skipped_reparse += 1;
                continue;
            }

            let kind = if meta.is_dir() {
                "dir"
            } else if is_symlink {
                "link"
            } else {
                "file"
            };

            let is_target_dir = if is_symlink && options.follow_links {
                std::fs::metadata(&path)
                    .map(|m| m.is_dir())
                    .unwrap_or(false)
            } else {
                meta.is_dir()
            };

            if is_target_dir {
                let Ok(canon) = std::fs::canonicalize(&path) else {
                    continue;
                };
                if !visited_dirs.insert(canon) {
                    stopped_cycle += 1;
                    continue;
                }
            }

            let frn = stable_walk_id(&mount, &path_str);
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64);
            let attrs = file_attributes(&meta);
            let size = if kind == "file" {
                Some(meta.len() as i64)
            } else {
                None
            };

            tx.execute(
                "INSERT INTO tachyon_files (volume_id, frn, parent_frn, name, depth, kind, size, mtime, attrs)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(volume_id, frn) DO UPDATE SET
                   parent_frn = excluded.parent_frn,
                   name = excluded.name,
                   depth = excluded.depth,
                   kind = excluded.kind,
                   size = excluded.size,
                   mtime = excluded.mtime,
                   attrs = excluded.attrs",
                params![
                    volume_id,
                    frn,
                    dir_frn,
                    name,
                    depth + 1,
                    kind,
                    size,
                    mtime,
                    attrs
                ],
            )
            .map_err(map_sqlite_err)?;

            tx.execute(
                "DELETE FROM tachyon_fts WHERE volume_id = ?1 AND frn = ?2",
                params![volume_id, frn],
            )
            .map_err(map_sqlite_err)?;
            tx.execute(
                "INSERT INTO tachyon_fts (name, path, volume_id, frn) VALUES (?1, ?2, ?3, ?4)",
                params![fold::nfc(&name), path_str, volume_id, frn],
            )
            .map_err(map_sqlite_err)?;

            inserted += 1;
            if is_target_dir {
                queue.push_back((path, frn, depth + 1));
            }
            if let Some(max_items) = options.limit {
                if inserted >= max_items {
                    break;
                }
            }
        }
    }

    if total_seen > 0 && inserted == 0 && skipped_excluded == total_seen {
        return Err(Error::Refused(
            "exclusion pattern eliminated every entry in the target root".to_string(),
        ));
    }

    tx.execute(
        "UPDATE tachyon_volumes SET indexed_at = ?1, state = 'idle' WHERE id = ?2",
        params![now, volume_id],
    )
    .map_err(map_sqlite_err)?;
    tx.commit().map_err(map_sqlite_err)?;

    Ok(WalkReport {
        volume_id,
        inserted,
        skipped_reparse,
        skipped_excluded,
        stopped_cycle,
    })
}

/// Indexes the subtree below `dir_path` on a USN volume, keyed by real FRNs from `frn_of`
/// (a directory that was moved in from an excluded or unindexed area has no rows yet). Reparse
/// points are never followed. The directory's own row is already written by the USN batch.
#[allow(clippy::too_many_arguments)]
pub fn walk_subtree(
    conn: &mut Connection,
    volume_id: i64,
    mount: &str,
    dir_path: &Path,
    dir_frn: i64,
    dir_depth: i64,
    options: &WalkOptions,
    frn_of: &dyn Fn(&Path) -> Option<i64>,
) -> Result<usize> {
    let matcher = Excludes::new(options.excludes.clone(), options.default_excludes);
    let mount_len = mount.trim_end_matches(['\\', '/']).len();
    let tx = conn.transaction().map_err(map_sqlite_err)?;
    let mut queue: VecDeque<(PathBuf, i64, i64)> = VecDeque::new();
    queue.push_back((dir_path.to_path_buf(), dir_frn, dir_depth));
    let mut inserted = 0usize;
    while let Some((path, parent_frn, depth)) = queue.pop_front() {
        let Ok(entries) = std::fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            let child = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let child_str = child.to_string_lossy().into_owned();
            let rel = child_str.get(mount_len..).unwrap_or(&child_str);
            if matcher.is_excluded(&name, &child_str, rel) {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(&child) else {
                continue;
            };
            if meta.file_type().is_symlink() || is_reparse_point(&meta) {
                continue;
            }
            let Some(frn) = frn_of(&child) else { continue };
            let kind = if meta.is_dir() { "dir" } else { "file" };
            let size = (kind == "file").then_some(meta.len() as i64);
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64);
            tx.execute(
                "INSERT INTO tachyon_files (volume_id, frn, parent_frn, name, depth, kind, size, mtime, attrs)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(volume_id, frn) DO UPDATE SET
                   parent_frn = excluded.parent_frn, name = excluded.name, depth = excluded.depth,
                   kind = excluded.kind, size = excluded.size, mtime = excluded.mtime,
                   attrs = excluded.attrs",
                params![
                    volume_id,
                    frn,
                    parent_frn,
                    name,
                    depth + 1,
                    kind,
                    size,
                    mtime,
                    file_attributes(&meta)
                ],
            )
            .map_err(map_sqlite_err)?;
            tx.execute(
                "DELETE FROM tachyon_fts WHERE volume_id = ?1 AND frn = ?2",
                params![volume_id, frn],
            )
            .map_err(map_sqlite_err)?;
            tx.execute(
                "INSERT INTO tachyon_fts (name, path, volume_id, frn) VALUES (?1, ?2, ?3, ?4)",
                params![fold::nfc(&name), child_str, volume_id, frn],
            )
            .map_err(map_sqlite_err)?;
            inserted += 1;
            if kind == "dir" {
                queue.push_back((child, frn, depth + 1));
            }
        }
    }
    tx.commit().map_err(map_sqlite_err)?;
    Ok(inserted)
}

pub fn stable_walk_id(mount: &str, path: &str) -> i64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in mount.as_bytes().iter().chain(path.as_bytes()) {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    // Keep non-negative i64 and avoid colliding with root_frn = 1.
    let positive = (h & 0x7fff_ffff_ffff_ffff) as i64;
    if positive <= 1 {
        2
    } else {
        positive
    }
}

/// User-glob exclusion check kept for callers that have no default-exclude context.
pub fn is_excluded(name: &str, full_path: &str, excludes: &[String]) -> bool {
    Excludes::new(excludes.to_vec(), false).is_excluded(name, full_path, "")
}

/// Real `FILE_ATTRIBUTE_*` bits on Windows; 0 elsewhere (F10).
#[cfg(windows)]
fn file_attributes(meta: &std::fs::Metadata) -> i64 {
    use std::os::windows::fs::MetadataExt;
    i64::from(meta.file_attributes())
}

#[cfg(not(windows))]
fn file_attributes(_meta: &std::fs::Metadata) -> i64 {
    0
}

#[cfg(windows)]
fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT_BIT: u32 = 0x0400;
    (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT_BIT) != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_meta: &std::fs::Metadata) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use tachyon_core::db::{open_writer, upsert_volume};

    #[test]
    fn subtree_walk_writes_frn_keyed_rows_and_honours_excludes() {
        let base = std::env::temp_dir().join(format!("tachyon-sub-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("moved");
        std::fs::create_dir_all(root.join("inner")).unwrap();
        std::fs::create_dir_all(root.join("node_modules")).unwrap();
        std::fs::write(root.join("inner/a.txt"), b"abc").unwrap();
        std::fs::write(root.join("node_modules/x.js"), b"x").unwrap();
        let mut conn = open_writer(&base.join("sugu.sqlite"), 2000).unwrap();
        let mount = base.to_string_lossy().into_owned();
        let vol = upsert_volume(&conn, &mount, Some(1), "usn", Some(1), Some(5), "idle").unwrap();
        let opts = WalkOptions {
            default_excludes: true,
            ..Default::default()
        };
        let frn_of = |p: &Path| Some(stable_walk_id("t", &p.to_string_lossy()));
        let n = walk_subtree(&mut conn, vol, &mount, &root, 77, 1, &opts, &frn_of).unwrap();
        assert_eq!(n, 2);
        let rows: Vec<(String, i64, i64, Option<i64>)> = conn
            .prepare("SELECT name, depth, parent_frn, size FROM tachyon_files ORDER BY depth")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(rows[0].0, "inner");
        assert_eq!((rows[0].1, rows[0].2), (2, 77));
        assert_eq!(
            (rows[1].0.as_str(), rows[1].1, rows[1].3),
            ("a.txt", 3, Some(3))
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
