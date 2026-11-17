//! Tests for the F01-F29 feature work that need a real SQLite file.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use tachyon_core::db::{open_readonly, open_writer};
use tachyon_core::query::{query_index, QueryFilter};
use tachyon_idx::walk::{walk_directory, WalkOptions};

static SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(label: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("tachyon-feat-{}-{n}-{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

#[test]
fn walk_drops_default_excluded_subtrees() {
    let dir = temp_dir("default-excludes");
    let root = dir.join("tree");
    std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("node_modules/pkg/index_needle.js"), b"x").unwrap();
    std::fs::write(root.join("src/main_needle.rs"), b"x").unwrap();

    let mut conn = open_writer(&dir.join("sugu.sqlite"), 2000).unwrap();
    let opts = WalkOptions {
        default_excludes: true,
        ..Default::default()
    };
    walk_directory(&mut conn, &root, &opts, 1).unwrap();
    let ro = open_readonly(&dir.join("sugu.sqlite"), 2000).unwrap();
    let resp = query_index(&ro, "needle", &QueryFilter::default()).unwrap();
    let names: Vec<_> = resp.results.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, vec!["main_needle.rs"]);
    let pkg: i64 = ro
        .query_row(
            "SELECT COUNT(*) FROM tachyon_files WHERE name IN ('node_modules','pkg')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(pkg, 0, "excluded subtree must be absent, not hidden");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nfd_file_name_is_found_by_nfc_query_and_stored_nfc_in_fts() {
    let dir = temp_dir("nfc");
    let root = dir.join("tree");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("Cafe\u{301}_menu.txt"), b"x").unwrap();
    let mut conn = open_writer(&dir.join("sugu.sqlite"), 2000).unwrap();
    walk_directory(&mut conn, &root, &WalkOptions::default(), 1).unwrap();
    let ro = open_readonly(&dir.join("sugu.sqlite"), 2000).unwrap();
    let resp = query_index(&ro, "CAFÉ_menu", &QueryFilter::default()).unwrap();
    assert_eq!(resp.results.len(), 1);
    let stored: String = ro
        .query_row("SELECT name FROM tachyon_fts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(stored, "Café_menu.txt");
    let _ = std::fs::remove_dir_all(&dir);
}
