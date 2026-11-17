//! Unicode normalization and case folding shared by the indexer, the query engine and the CLI (F11).
//!
//! Index names are stored NFC. Comparison keys are NFC followed by Unicode lowercase, so
//! `Café` typed with a combining accent matches `Café` stored precomposed, and `ÜBER` matches
//! `über` (SQLite's own `lower()` only handles ASCII).

use rusqlite::functions::FunctionFlags;
use rusqlite::Connection;
use unicode_normalization::UnicodeNormalization;

/// `tachyon_meta` key recording which normalization form `tachyon_fts.name` holds.
pub const FTS_FORM_KEY: &str = "fts_name_form";
/// Value of [`FTS_FORM_KEY`] once every FTS name is NFC.
pub const FTS_FORM_NFC: &str = "nfc1";

/// Returns `s` in Unicode normalization form C.
pub fn nfc(s: &str) -> String {
    s.nfc().collect()
}

/// Comparison key: NFC, then Unicode lowercase.
pub fn key(s: &str) -> String {
    nfc(s).to_lowercase()
}

/// Ledger and cache key for a file path: the folded path text.
pub fn path_key(path: &str) -> String {
    key(path)
}

/// Registers the `tachyon_fold(text)` SQL function on `conn`. It does not touch the schema.
pub fn register(conn: &Connection) -> rusqlite::Result<()> {
    conn.create_scalar_function(
        "tachyon_fold",
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let text: Option<String> = ctx.get(0)?;
            Ok(text.map(|t| key(&t)))
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfd_and_nfc_compare_equal() {
        let nfd = "Cafe\u{301}";
        assert_ne!(nfd, "Café");
        assert_eq!(nfc(nfd), "Café");
        assert_eq!(key(nfd), key("CAFÉ"));
    }

    #[test]
    fn key_lowercases_non_ascii() {
        assert_eq!(key("ÜBER"), "über");
        assert_eq!(key("ΑΒΓ"), "αβγ");
    }

    #[test]
    fn sql_function_folds_non_ascii() {
        let conn = Connection::open_in_memory().unwrap();
        register(&conn).unwrap();
        let got: String = conn
            .query_row("SELECT tachyon_fold('ÜBER Cafe\u{301}')", [], |r| r.get(0))
            .unwrap();
        assert_eq!(got, "über café");
        let lower: String = conn
            .query_row("SELECT lower('ÜBER')", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            lower, "Über",
            "SQLite lower() leaves non-ASCII letters alone"
        );
        let null: Option<String> = conn
            .query_row("SELECT tachyon_fold(NULL)", [], |r| r.get(0))
            .unwrap();
        assert!(null.is_none());
    }
}
