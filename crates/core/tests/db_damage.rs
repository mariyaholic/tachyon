//! A damaged index file must fail with a message a person can act on, never a panic and never a
//! silent empty answer. The palette and the CLI both open the ledger read-only.

use std::path::PathBuf;

use tachyon_core::db::{open_readonly, open_writer, put_usn_fts, upsert_volume};
use tachyon_core::exit::Error;

fn home(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tachyon-damage-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_zero_length_index_is_named_as_empty() {
    let dir = home("zero");
    let db = dir.join("sugu.sqlite");
    std::fs::write(&db, b"").unwrap();
    match open_readonly(&db, 200) {
        Err(Error::Refused(message)) => {
            assert!(message.contains("empty"), "{message}");
            assert!(message.contains("0 bytes"), "{message}");
        }
        other => panic!("a 0-byte index opened: {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_foreign_file_is_refused_not_panicked() {
    let dir = home("garbage");
    let db = dir.join("sugu.sqlite");
    std::fs::write(&db, b"this is not a database, it is a note about one\n").unwrap();
    match open_readonly(&db, 200) {
        Err(error) => assert!(!error.to_string().is_empty()),
        Ok(_) => panic!("a text file opened as an index"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_ledger_fits_back_together_after_a_partial_write() {
    let dir = home("partial");
    let db = dir.join("sugu.sqlite");
    {
        let conn = open_writer(&db, 2000).unwrap();
        let vol = upsert_volume(&conn, r"C:\", Some(7), "usn", Some(1), Some(5), "idle").unwrap();
        for i in 0..50 {
            let frn = 100 + i;
            let name = format!("row{i}.txt");
            conn.execute(
                "INSERT INTO tachyon_files (volume_id, frn, parent_frn, name, depth, kind)
                 VALUES (?1, ?2, 5, ?3, 1, 'file')",
                rusqlite::params![vol, frn, name],
            )
            .unwrap();
            put_usn_fts(&conn, vol, frn, &name, &format!(r"C:\{name}")).unwrap();
        }
    }
    // A half-written row: the files row exists and its FTS row is gone.
    {
        let conn = tachyon_core::db::open_writer(&db, 2000).unwrap();
        conn.execute("DELETE FROM tachyon_fts WHERE frn = 100", [])
            .unwrap();
    }
    let conn = open_readonly(&db, 2000).unwrap();
    let hits = tachyon_core::query::query_index(
        &conn,
        "row101",
        &tachyon_core::query::QueryFilter::default(),
    )
    .unwrap();
    assert!(
        !hits.results.is_empty(),
        "the index still answers after a partial write: {hits:?}"
    );
    assert!(
        hits.results.iter().all(|r| r.frn != 100),
        "a deleted FTS row cannot come back"
    );
    assert_eq!(
        tachyon_core::db::fts_path(&conn, 1, 100).unwrap(),
        None,
        "the removed row stays removed"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
