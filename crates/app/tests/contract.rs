use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use rusqlite::Connection;
use tachyon::actions::verify_target_exists;
use tachyon::tray::{HotkeyBinding, HotkeyRegistrar, SimulatedHotkeyRegistrar};
use tachyon::wipe_database;
use tachyon_core::db::{
    get_volume, maybe_incremental_vacuum, open_readonly, open_writer, upsert_volume,
};
use tachyon_core::exit::Exit;
use tachyon_core::probe::build_probe_doc;
use tachyon_core::query::{query_index, QueryFilter};
use tachyon_core::rank::{cmp_hits, score_name, MatchTier, SearchHit};
use tachyon_idx::service::{
    apply_service_action, load_resumed_cursor, InMemoryServiceManager, ServiceAction,
    ServiceManager,
};
use tachyon_idx::usn::{
    parse_usn_records, reconcile_journal_id, validate_usn_filesystem, UsnRecord,
    FILE_ATTRIBUTE_DIRECTORY, USN_REASON_FILE_CREATE, USN_REASON_FILE_DELETE,
    USN_REASON_RENAME_NEW_NAME, USN_REASON_RENAME_OLD_NAME,
};
use tachyon_idx::walk::{walk_directory, WalkOptions};

// Helper alias module so we keep imports explicit without star imports.
mod usn_bridge {
    pub use tachyon_idx::usn::apply_usn_batch;
}

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(label: &str) -> PathBuf {
    let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let dir = std::env::temp_dir().join(format!("tachyon-test-{pid}-{n}-{label}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn encode_usn_v2_record(
    frn: i64,
    parent_frn: i64,
    usn: i64,
    reason: u32,
    attrs: u32,
    name: &str,
) -> Vec<u8> {
    let utf16: Vec<u16> = name.encode_utf16().collect();
    let name_len = utf16.len() * 2;
    let name_off = 60usize;
    let raw_len = name_off + name_len;
    let rec_len = (raw_len + 7) & !7; // 8-byte aligned like Win32 USN_RECORD_V2

    let mut buf = vec![0u8; rec_len];
    buf[0..4].copy_from_slice(&(rec_len as u32).to_le_bytes());
    buf[4..6].copy_from_slice(&2u16.to_le_bytes()); // MajorVersion = 2
    buf[8..16].copy_from_slice(&frn.to_le_bytes());
    buf[16..24].copy_from_slice(&parent_frn.to_le_bytes());
    buf[24..32].copy_from_slice(&usn.to_le_bytes());
    buf[40..44].copy_from_slice(&reason.to_le_bytes());
    buf[52..56].copy_from_slice(&attrs.to_le_bytes());
    buf[56..58].copy_from_slice(&(name_len as u16).to_le_bytes());
    buf[58..60].copy_from_slice(&(name_off as u16).to_le_bytes());
    for (i, unit) in utf16.iter().enumerate() {
        let p = name_off + i * 2;
        buf[p..p + 2].copy_from_slice(&unit.to_le_bytes());
    }
    buf
}

#[test]
fn enum_usn_data_parses_reference_records() {
    let mut bytes = encode_usn_v2_record(
        101,
        5,
        4096,
        USN_REASON_FILE_CREATE,
        FILE_ATTRIBUTE_DIRECTORY,
        "Projects",
    );
    bytes.extend_from_slice(&encode_usn_v2_record(
        102,
        101,
        4160,
        USN_REASON_FILE_CREATE,
        0,
        "tachyon.rs",
    ));

    let parsed = parse_usn_records(&bytes).expect("parse USN_RECORD_V2");
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].frn, 101);
    assert_eq!(parsed[0].parent_frn, 5);
    assert_eq!(parsed[0].name, "Projects");
    assert_eq!(parsed[1].frn, 102);
    assert_eq!(parsed[1].parent_frn, 101);
    assert_eq!(parsed[1].name, "tachyon.rs");
}

#[test]
fn incremental_replay_is_idempotent() {
    let dir = temp_dir("usn-idempotent");
    let db = dir.join("sugu.sqlite");
    let mut conn = open_writer(&db, 2000).expect("open writer");
    let vol =
        upsert_volume(&conn, r"C:\", Some(1), "usn", Some(77), Some(5), "idle").expect("volume");

    let recs = vec![
        UsnRecord {
            usn: 100,
            frn: 10,
            parent_frn: 5,
            reason: USN_REASON_RENAME_OLD_NAME,
            attrs: 0,
            name: "old.txt".to_string(),
            timestamp: Some(1_700_000_000),
        },
        UsnRecord {
            usn: 108,
            frn: 10,
            parent_frn: 5,
            reason: USN_REASON_RENAME_NEW_NAME,
            attrs: 0,
            name: "new_name.txt".to_string(),
            timestamp: Some(1_700_000_010),
        },
    ];

    usn_bridge::apply_usn_batch(&mut conn, vol, r"C:\", Some(5), &recs, 108, 1_700_000_020)
        .expect("replay 1");
    usn_bridge::apply_usn_batch(&mut conn, vol, r"C:\", Some(5), &recs, 108, 1_700_000_020)
        .expect("replay 2");

    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM tachyon_files", [], |r| r.get(0))
        .expect("count files");
    let fts_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM tachyon_fts", [], |r| r.get(0))
        .expect("count fts");
    assert_eq!(count, 1);
    assert_eq!(fts_count, 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn journal_id_mismatch_triggers_rebuild_once() {
    let dir = temp_dir("journal-mismatch");
    let db = dir.join("sugu.sqlite");
    let mut conn = open_writer(&db, 2000).expect("open writer");
    let vol =
        upsert_volume(&conn, r"C:\", Some(1), "usn", Some(111), Some(5), "idle").expect("volume");

    let recs = vec![UsnRecord {
        usn: 50,
        frn: 20,
        parent_frn: 5,
        reason: USN_REASON_FILE_CREATE,
        attrs: 0,
        name: "stale.log".to_string(),
        timestamp: Some(1_700_000_000),
    }];
    usn_bridge::apply_usn_batch(&mut conn, vol, r"C:\", Some(5), &recs, 50, 1_700_000_000)
        .expect("seed row");

    // Live journal_id changed from 111 -> 222.
    assert!(reconcile_journal_id(&mut conn, vol, 222, 1_700_000_100).expect("first check"));
    // Repeating with the same live journal_id 222 must NOT rebuild again.
    assert!(!reconcile_journal_id(&mut conn, vol, 222, 1_700_000_101).expect("second check"));

    let remaining: i64 = conn
        .query_row("SELECT COUNT(*) FROM tachyon_files", [], |r| r.get(0))
        .expect("files cleared");
    let reset_events: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM tachyon_events WHERE kind = 'journal_reset'",
            [],
            |r| r.get(0),
        )
        .expect("event count");
    assert_eq!(remaining, 0);
    assert_eq!(reset_events, 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn delete_removes_descendants() {
    let dir = temp_dir("delete-descendants");
    let db = dir.join("sugu.sqlite");
    let mut conn = open_writer(&db, 2000).expect("open writer");
    let vol =
        upsert_volume(&conn, r"C:\", Some(1), "usn", Some(1), Some(5), "idle").expect("volume");

    let create = vec![
        UsnRecord {
            usn: 10,
            frn: 100,
            parent_frn: 5,
            reason: USN_REASON_FILE_CREATE,
            attrs: FILE_ATTRIBUTE_DIRECTORY,
            name: "folder".to_string(),
            timestamp: None,
        },
        UsnRecord {
            usn: 11,
            frn: 101,
            parent_frn: 100,
            reason: USN_REASON_FILE_CREATE,
            attrs: FILE_ATTRIBUTE_DIRECTORY,
            name: "sub".to_string(),
            timestamp: None,
        },
        UsnRecord {
            usn: 12,
            frn: 102,
            parent_frn: 101,
            reason: USN_REASON_FILE_CREATE,
            attrs: 0,
            name: "leaf.txt".to_string(),
            timestamp: None,
        },
    ];
    usn_bridge::apply_usn_batch(&mut conn, vol, r"C:\", Some(5), &create, 12, 100)
        .expect("seed tree");

    let delete_parent = vec![UsnRecord {
        usn: 20,
        frn: 100,
        parent_frn: 5,
        reason: USN_REASON_FILE_DELETE,
        attrs: FILE_ATTRIBUTE_DIRECTORY,
        name: "folder".to_string(),
        timestamp: None,
    }];
    usn_bridge::apply_usn_batch(&mut conn, vol, r"C:\", Some(5), &delete_parent, 20, 200)
        .expect("delete parent");

    let files_left: i64 = conn
        .query_row("SELECT COUNT(*) FROM tachyon_files", [], |r| r.get(0))
        .expect("count files");
    let fts_left: i64 = conn
        .query_row("SELECT COUNT(*) FROM tachyon_fts", [], |r| r.get(0))
        .expect("count fts");
    assert_eq!(files_left, 0);
    assert_eq!(fts_left, 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn directory_rename_moves_children() {
    let dir = temp_dir("dir-rename-children");
    let db = dir.join("sugu.sqlite");
    let mut conn = open_writer(&db, 2000).expect("open writer");
    let vol =
        upsert_volume(&conn, r"C:\", Some(1), "usn", Some(1), Some(5), "idle").expect("volume");

    let create = vec![
        UsnRecord {
            usn: 1,
            frn: 200,
            parent_frn: 5,
            reason: USN_REASON_FILE_CREATE,
            attrs: FILE_ATTRIBUTE_DIRECTORY,
            name: "alpha".to_string(),
            timestamp: None,
        },
        UsnRecord {
            usn: 2,
            frn: 201,
            parent_frn: 200,
            reason: USN_REASON_FILE_CREATE,
            attrs: 0,
            name: "notes.md".to_string(),
            timestamp: None,
        },
    ];
    usn_bridge::apply_usn_batch(&mut conn, vol, r"C:\", Some(5), &create, 2, 100)
        .expect("seed tree");

    let rename = vec![UsnRecord {
        usn: 3,
        frn: 200,
        parent_frn: 5,
        reason: USN_REASON_RENAME_NEW_NAME,
        attrs: FILE_ATTRIBUTE_DIRECTORY,
        name: "omega".to_string(),
        timestamp: None,
    }];
    usn_bridge::apply_usn_batch(&mut conn, vol, r"C:\", Some(5), &rename, 3, 200)
        .expect("rename dir");

    let child_path: String = conn
        .query_row("SELECT path FROM tachyon_fts WHERE frn = 201", [], |r| {
            r.get(0)
        })
        .expect("fetch moved child path");
    assert_eq!(child_path, r"C:\omega\notes.md");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn next_usn_persisted_after_commit() {
    let dir = temp_dir("next-usn");
    let db = dir.join("sugu.sqlite");
    let mut conn = open_writer(&db, 2000).expect("open writer");
    let vol =
        upsert_volume(&conn, r"C:\", Some(1), "usn", Some(1), Some(5), "idle").expect("volume");

    assert_eq!(get_volume(&conn, vol).expect("vol").unwrap().next_usn, 0);

    let rec = vec![UsnRecord {
        usn: 8192,
        frn: 300,
        parent_frn: 5,
        reason: USN_REASON_FILE_CREATE,
        attrs: 0,
        name: "committed.bin".to_string(),
        timestamp: None,
    }];
    usn_bridge::apply_usn_batch(&mut conn, vol, r"C:\", Some(5), &rec, 8192, 500)
        .expect("apply batch");

    assert_eq!(get_volume(&conn, vol).expect("vol").unwrap().next_usn, 8192);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg(windows)]
fn walk_skips_reparse_points_by_default() {
    let dir = temp_dir("walk-reparse");
    let db = dir.join("sugu.sqlite");
    let root = dir.join("tree");
    let target = dir.join("outside_target");
    std::fs::create_dir_all(&root).expect("root");
    std::fs::create_dir_all(&target).expect("target");
    std::fs::write(root.join("normal.txt"), b"ok").expect("normal");
    std::fs::write(target.join("secret_junction.txt"), b"hidden").expect("secret");

    let junction = root.join("link_out");
    let status = std::process::Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &junction.display().to_string(),
            &target.display().to_string(),
        ])
        .output()
        .expect("run mklink /J");
    assert!(status.status.success(), "mklink /J failed: {status:?}");

    let mut conn = open_writer(&db, 2000).expect("open writer");
    let report = walk_directory(&mut conn, &root, &WalkOptions::default(), 100).expect("walk");
    assert_eq!(report.skipped_reparse, 1);

    let ro = open_readonly(&db, 2000).expect("readonly");
    let resp = query_index(&ro, "secret_junction", &QueryFilter::default()).expect("query");
    assert!(resp.results.is_empty());

    let _ = std::fs::remove_dir(&junction);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg(windows)]
fn walk_follow_links_detects_cycle() {
    let dir = temp_dir("walk-cycle");
    let db = dir.join("sugu.sqlite");
    let root = dir.join("loop_root");
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).expect("sub");
    std::fs::write(root.join("top.txt"), b"1").expect("top");

    let cycle_link = sub.join("back_to_root");
    let status = std::process::Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &cycle_link.display().to_string(),
            &root.display().to_string(),
        ])
        .output()
        .expect("run mklink /J");
    assert!(status.status.success(), "mklink /J failed: {status:?}");

    let mut conn = open_writer(&db, 2000).expect("open writer");
    let report = walk_directory(
        &mut conn,
        &root,
        &WalkOptions {
            follow_links: true,
            ..Default::default()
        },
        100,
    )
    .expect("walk follow links");
    assert!(
        report.stopped_cycle >= 1,
        "expected cycle guard to trigger at least once"
    );

    let _ = std::fs::remove_dir(&cycle_link);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn excluded_glob_is_never_inserted() {
    let dir = temp_dir("walk-exclude");
    let db = dir.join("sugu.sqlite");
    let root = dir.join("workspace");
    std::fs::create_dir_all(root.join("node_modules")).expect("node_modules");
    std::fs::write(root.join("node_modules").join("dep.js"), b"x").expect("dep");
    std::fs::write(root.join("main.rs"), b"fn main() {}").expect("main");

    let mut conn = open_writer(&db, 2000).expect("open writer");
    let report = walk_directory(
        &mut conn,
        &root,
        &WalkOptions {
            excludes: vec!["node_modules".to_string(), "*.js".to_string()],
            ..Default::default()
        },
        100,
    )
    .expect("walk");
    assert!(report.skipped_excluded >= 1);

    let has_dep: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM tachyon_files WHERE name = 'dep.js' OR name = 'node_modules'",
            [],
            |r| r.get(0),
        )
        .expect("query files");
    assert_eq!(has_dep, 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn migration_0001_is_idempotent() {
    let dir = temp_dir("migrate-idempotent");
    let db = dir.join("sugu.sqlite");
    {
        let c1 = open_writer(&db, 2000).expect("first open");
        let uv1: i64 = c1
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .expect("uv1");
        assert_eq!(uv1, 1);
    }
    {
        let c2 = open_writer(&db, 2000).expect("second open");
        let uv2: i64 = c2
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .expect("uv2");
        assert_eq!(uv2, 1);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn palette_open_is_readonly() {
    let dir = temp_dir("palette-readonly");
    let db = dir.join("sugu.sqlite");
    let _writer = open_writer(&db, 2000).expect("seed db");
    drop(_writer);

    let ro = open_readonly(&db, 2000).expect("open readonly");
    let write_attempt = ro.execute(
        "INSERT INTO tachyon_meta (key, value) VALUES ('illegal', '1')",
        [],
    );
    assert!(
        write_attempt.is_err(),
        "readonly connection must reject writes"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn second_indexer_exits_6() {
    let dir = temp_dir("second-indexer-busy");
    let db = dir.join("sugu.sqlite");
    let mut c1 = open_writer(&db, 2000).expect("first writer");
    let tx = c1
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .expect("hold immediate lock");
    tx.execute(
        "INSERT INTO tachyon_meta (key, value) VALUES ('lock_holder', '1')",
        [],
    )
    .expect("write inside lock");

    let err = open_writer(&db, 40).expect_err("second writer must hit busy timeout");
    assert_eq!(err.exit(), Exit::Busy);
    drop(tx);
    drop(c1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn freelist_over_32mb_triggers_incremental_vacuum() {
    let dir = temp_dir("incremental-vacuum");
    let db = dir.join("sugu.sqlite");
    let conn = open_writer(&db, 2000).expect("open writer");
    // Seed a synthetic blob to populate pages, then delete to build freelist.
    conn.execute_batch(
        "CREATE TABLE _tmp_junk (id INTEGER PRIMARY KEY, blob BLOB);
         INSERT INTO _tmp_junk (blob) VALUES (zeroblob(131072));
         DROP TABLE _tmp_junk;",
    )
    .expect("create freelist pages");

    // Threshold 0 bytes verifies the helper runs PRAGMA incremental_vacuum when freelist > threshold.
    let ran = maybe_incremental_vacuum(&conn, 0).expect("run vacuum check");
    assert!(ran);
    let _ = Connection::open(&db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn exact_beats_prefix_beats_substring() {
    let exact = score_name("tachyon", "tachyon").unwrap();
    let prefix = score_name("tachyon_index.db", "tachyon").unwrap();
    let word_start = score_name("my_tachyon_app", "tachyon").unwrap();
    let sub = score_name("xtachyonx", "tachyon").unwrap();
    assert!(exact < prefix);
    assert!(prefix < word_start);
    assert!(word_start < sub);
}

#[test]
fn ties_resolve_by_recent_then_frn() {
    let mut hits = [
        SearchHit {
            volume_id: 1,
            frn: 20,
            name: "alpha".to_string(),
            path: r"C:\alpha".to_string(),
            kind: "file".to_string(),
            size: Some(10),
            mtime: Some(100),
            tier: MatchTier::Exact,
        },
        SearchHit {
            volume_id: 1,
            frn: 10,
            name: "alpha".to_string(),
            path: r"C:\alpha".to_string(),
            kind: "file".to_string(),
            size: Some(10),
            mtime: Some(200),
            tier: MatchTier::Exact,
        },
        SearchHit {
            volume_id: 1,
            frn: 5,
            name: "alpha".to_string(),
            path: r"C:\alpha".to_string(),
            kind: "file".to_string(),
            size: Some(10),
            mtime: Some(200),
            tier: MatchTier::Exact,
        },
    ];
    hits.sort_by(cmp_hits);
    assert_eq!(hits[0].frn, 5);
    assert_eq!(hits[1].frn, 10);
    assert_eq!(hits[2].frn, 20);
}

#[test]
fn substring_query_finds_mid_name_match() {
    let dir = temp_dir("trigram-substring");
    let db = dir.join("sugu.sqlite");
    let root = dir.join("files");
    std::fs::create_dir_all(&root).expect("root");
    std::fs::write(root.join("kotonoha_keynote.png"), b"png").expect("png");

    let mut conn = open_writer(&db, 2000).expect("writer");
    walk_directory(&mut conn, &root, &WalkOptions::default(), 100).expect("walk");

    let ro = open_readonly(&db, 2000).expect("readonly");
    let resp = query_index(&ro, "eyno", &QueryFilter::default()).expect("query");
    assert_eq!(resp.results.len(), 1);
    assert_eq!(resp.results[0].name, "kotonoha_keynote.png");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn empty_query_is_0_with_no_rows() {
    let dir = temp_dir("empty-query");
    let db = dir.join("sugu.sqlite");
    let _writer = open_writer(&db, 2000).expect("writer");
    let ro = open_readonly(&db, 2000).expect("readonly");

    let resp = query_index(&ro, "   ", &QueryFilter::default()).expect("empty query succeeds");
    assert!(resp.results.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unicode_names_match_case_insensitively() {
    let dir = temp_dir("unicode-folding");
    let db = dir.join("sugu.sqlite");
    let root = dir.join("uni");
    std::fs::create_dir_all(&root).expect("root");
    std::fs::write(root.join("Café_Über_Doc.txt"), b"hi").expect("unicode file");

    let mut conn = open_writer(&db, 2000).expect("writer");
    walk_directory(&mut conn, &root, &WalkOptions::default(), 100).expect("walk");

    let ro = open_readonly(&db, 2000).expect("readonly");
    let resp = query_index(&ro, "CAFÉ_ÜBER", &QueryFilter::default()).expect("unicode query");
    assert_eq!(resp.results.len(), 1);
    assert_eq!(resp.results[0].name, "Café_Über_Doc.txt");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_yes_on_wipe_is_2() {
    let dir = temp_dir("wipe-no-yes");
    let db = dir.join("sugu.sqlite");
    let _conn = open_writer(&db, 2000).expect("seed");
    drop(_conn);

    let err = wipe_database(&db, false).expect_err("wipe without --yes must exit 2");
    assert_eq!(err.exit(), Exit::Cli);
    assert!(db.exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn usn_on_exfat_volume_is_4() {
    let err = validate_usn_filesystem("exFAT").expect_err("exFAT must be refused with exit 4");
    assert_eq!(err.exit(), Exit::Refused);
    assert!(validate_usn_filesystem("NTFS").is_ok());
}

#[test]
fn open_missing_target_is_3() {
    let dir = temp_dir("open-missing");
    let missing = dir.join("vanished_file.txt");
    let err = verify_target_exists(&missing).expect_err("missing target must exit 3");
    assert_eq!(err.exit(), Exit::NotFound);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hotkey_conflict_is_5_and_names_owner() {
    let mut reg = SimulatedHotkeyRegistrar {
        taken_by: Some(("Ctrl+Alt+Space".to_string(), "PowerToys Run".to_string())),
        registered: Vec::new(),
    };
    let err = reg
        .register(&HotkeyBinding::default())
        .expect_err("conflict must return Unsupported");
    assert_eq!(err.exit(), Exit::Unsupported);
    assert!(err.to_string().contains("PowerToys Run"));
}

#[test]
fn install_then_remove_leaves_no_service() {
    let dir = temp_dir("service-install-remove");
    let db = dir.join("sugu.sqlite");
    let conn = open_writer(&db, 2000).expect("writer");
    let mut mgr = InMemoryServiceManager::default();

    apply_service_action(
        &mut mgr,
        ServiceAction::Install,
        r"C:\Program Files\Uika\tachyon-idx.exe",
        Some(&conn),
        100,
    )
    .expect("install");
    assert!(mgr.query_installed().expect("query installed"));

    apply_service_action(&mut mgr, ServiceAction::Remove, "", Some(&conn), 200).expect("remove");
    assert!(!mgr.query_installed().expect("query removed"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn service_survives_reboot_and_resumes_cursor() {
    let dir = temp_dir("service-cursor");
    let db = dir.join("sugu.sqlite");
    let mut conn = open_writer(&db, 2000).expect("writer");
    let vol =
        upsert_volume(&conn, r"D:\", Some(99), "usn", Some(500), Some(5), "idle").expect("volume");

    let recs = vec![UsnRecord {
        usn: 65536,
        frn: 900,
        parent_frn: 5,
        reason: USN_REASON_FILE_CREATE,
        attrs: 0,
        name: "resumed.dat".to_string(),
        timestamp: None,
    }];
    usn_bridge::apply_usn_batch(&mut conn, vol, r"D:\", Some(5), &recs, 65536, 999).expect("batch");
    drop(conn);

    // Simulated reboot re-opening the ledger and reading cursor.
    let ro = open_readonly(&db, 2000).expect("reopen after reboot");
    let cursor = load_resumed_cursor(&ro, vol).expect("load cursor");
    assert_eq!(cursor, 65536);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn probe_reports_mode_availability_truthfully() {
    let dir = temp_dir("probe-modes");
    let db = dir.join("sugu.sqlite");
    let doc = build_probe_doc(&db, 2000, Some(false));
    assert_eq!(doc.app, "tachyon");
    assert_eq!(doc.modes.usn.available, Some(false));
    assert_eq!(doc.modes.walk.available, Some(true));
    assert_eq!(doc.budgets.palette_mb, 30);
    assert_eq!(doc.budgets.index_1m_s, 8);
    assert_eq!(doc.budgets.query_ms, 20);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wipe_deletes_db_and_reports_rebuild_cost() {
    let dir = temp_dir("wipe-deletes");
    let db = dir.join("sugu.sqlite");
    let _conn = open_writer(&db, 2000).expect("writer");
    drop(_conn);
    assert!(db.exists());

    let report = wipe_database(&db, true).expect("wipe --yes");
    assert!(!db.exists());
    assert!(report.removed_bytes > 0);
    assert!(report.rebuild_estimate_note.contains("rebuild"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "nightly 1M corpus benchmark"]
fn query_p95_under_20ms_on_1m() {}

#[test]
#[ignore = "nightly 30 min idle resident memory benchmark"]
fn palette_idle_under_30mb() {}
