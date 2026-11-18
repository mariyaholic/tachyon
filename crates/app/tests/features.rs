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
fn nfd_file_name_is_found_with_or_without_accents_and_shown_as_named() {
    let dir = temp_dir("nfc");
    let root = dir.join("tree");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("Cafe\u{301}_menu.txt"), b"x").unwrap();
    let mut conn = open_writer(&dir.join("sugu.sqlite"), 2000).unwrap();
    walk_directory(&mut conn, &root, &WalkOptions::default(), 1).unwrap();
    let ro = open_readonly(&dir.join("sugu.sqlite"), 2000).unwrap();
    for q in ["CAFÉ_menu", "cafe_menu", "Cafe\u{301}_MENU"] {
        let resp = query_index(&ro, q, &QueryFilter::default()).unwrap();
        assert_eq!(resp.results.len(), 1, "{q:?}");
        assert_eq!(
            resp.results[0].name, "Cafe\u{301}_menu.txt",
            "display shows the name as it is on disk"
        );
    }
    let stored: String = ro
        .query_row("SELECT name FROM tachyon_fts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(stored, "cafe_menu.txt", "FTS holds the search form");
    let _ = std::fs::remove_dir_all(&dir);
}

fn tachyon(home: &std::path::Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_tachyon"))
        .args(args)
        .env("UIKA_HOME", home)
        .output()
        .expect("run tachyon")
}

#[test]
fn cli_null_output_has_only_paths_terminated_by_nul() {
    let dir = temp_dir("cli-null");
    let root = dir.join("tree");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("alpha needle.txt"), b"x").unwrap();
    std::fs::write(root.join("beta_needle.txt"), b"x").unwrap();
    let home = dir.join("home");
    let out = tachyon(&home, &["index", "--walk", root.to_str().unwrap()]);
    assert!(out.status.success(), "{out:?}");

    let out = tachyon(&home, &["query", "needle", "-0"]);
    assert!(out.status.success(), "{out:?}");
    let parts: Vec<&[u8]> = out.stdout.split(|b| *b == 0).collect();
    assert_eq!(parts.len(), 3, "two paths plus an empty tail: {parts:?}");
    assert!(parts[2].is_empty());
    let first = String::from_utf8_lossy(parts[0]);
    assert!(first.contains("needle") && !first.contains('['));

    let out = tachyon(&home, &["query", "needle", "--json", "--limit", "1"]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["results"].as_array().unwrap().len(), 1);
    assert_eq!(v["more"], true);
    assert!(v["filtered_by_access"].is_number());

    let out = tachyon(&home, &["query", "needle", "--offset", "1", "-l"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(text.lines().count(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn query_with_no_matches_exits_7_and_empty_text_exits_0() {
    let dir = temp_dir("cli-nomatch");
    let root = dir.join("tree");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("present.txt"), b"x").unwrap();
    let home = dir.join("home");
    assert!(tachyon(&home, &["index", "--walk", root.to_str().unwrap()])
        .status
        .success());
    assert_eq!(tachyon(&home, &["query", "present"]).status.code(), Some(0));
    for args in [
        &["query", "zzqqxx"][..],
        &["query", "zzqqxx", "--json"][..],
        &["query", "zzqqxx", "-0"][..],
    ] {
        let out = tachyon(&home, args);
        assert_eq!(
            out.status.code(),
            Some(7),
            "no matches is exit 7 (NoMatch): {out:?}"
        );
    }
    assert_eq!(tachyon(&home, &["query", ""]).status.code(), Some(0));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn programs_load_from_the_index_under_roots() {
    use tachyon_core::programs::{load_programs, ProgramRoot};
    let dir = temp_dir("programs");
    let root = dir.join("tree");
    std::fs::create_dir_all(root.join("Start/Office")).unwrap();
    std::fs::create_dir_all(root.join("bin/sub")).unwrap();
    std::fs::write(root.join("Start/Office/Word.lnk"), b"x").unwrap();
    std::fs::write(root.join("Start/readme.txt"), b"x").unwrap();
    std::fs::write(root.join("bin/tool.exe"), b"x").unwrap();
    std::fs::write(root.join("bin/sub/deep.exe"), b"x").unwrap();
    let mut conn = open_writer(&dir.join("sugu.sqlite"), 2000).unwrap();
    walk_directory(&mut conn, &root, &WalkOptions::default(), 1).unwrap();
    let ro = open_readonly(&dir.join("sugu.sqlite"), 2000).unwrap();
    let key = |p: &std::path::Path| tachyon_core::fold::key(&p.to_string_lossy());
    let roots = vec![
        ProgramRoot {
            key: key(&root.join("Start")),
            recursive: true,
        },
        ProgramRoot {
            key: key(&root.join("bin")),
            recursive: false,
        },
    ];
    let mut names: Vec<String> = load_programs(&ro, &roots)
        .unwrap()
        .into_iter()
        .map(|r| r.name)
        .collect();
    names.sort();
    assert_eq!(names, vec!["Word.lnk", "tool.exe"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wipe_removes_the_ui_ledger_too() {
    let dir = temp_dir("wipe-ui");
    let db = dir.join("sugu.sqlite");
    drop(open_writer(&db, 2000).unwrap());
    let ui = dir.join(tachyon_core::ui_db::UI_DB_FILE);
    let ledger = tachyon_core::ui_db::UiLedger::open(&ui).unwrap();
    ledger.record_launch(r"C:\a.txt", 1).unwrap();
    drop(ledger);
    let report = tachyon::wipe_database(&db, true).unwrap();
    assert!(report.removed_ui_ledger);
    assert!(!db.exists() && !ui.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn why_exit_codes_and_hotkey_set_round_trip() {
    let dir = temp_dir("why-hotkey");
    let root = dir.join("tree");
    std::fs::create_dir_all(root.join("node_modules")).unwrap();
    std::fs::write(root.join("keep.txt"), b"x").unwrap();
    let home = dir.join("home");
    assert!(tachyon(&home, &["index", "--walk", root.to_str().unwrap()])
        .status
        .success());

    let ok = tachyon(&home, &["why", root.join("keep.txt").to_str().unwrap()]);
    assert_eq!(
        ok.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&ok.stdout)
    );
    let bad = tachyon(
        &home,
        &["why", "--json", root.join("missing.txt").to_str().unwrap()],
    );
    assert_eq!(bad.status.code(), Some(3));
    let v: serde_json::Value = serde_json::from_slice(&bad.stdout).unwrap();
    assert_eq!(v["findable"], false);

    let set = tachyon(&home, &["hotkey", "set", "alt+ctrl+k"]);
    assert!(set.status.success(), "{set:?}");
    let show = tachyon(&home, &["hotkey", "show"]);
    assert_eq!(String::from_utf8_lossy(&show.stdout).trim(), "Ctrl+Alt+K");
    let bad = tachyon(&home, &["hotkey", "set", "K"]);
    assert_eq!(bad.status.code(), Some(2));
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(not(windows))]
#[test]
fn palette_without_arguments_is_unsupported_off_windows() {
    let dir = temp_dir("no-args");
    let out = tachyon(&dir.join("home"), &[]);
    assert_eq!(out.status.code(), Some(5));
    assert!(String::from_utf8_lossy(&out.stderr).contains("requires Windows"));
    let _ = std::fs::remove_dir_all(&dir);
}
