//! Unicode normalization and case folding shared by the indexer, the query engine and the CLI (F11).
//!
//! Two keys, for two jobs:
//!
//! - [`key`] (identity): NFC, then Unicode lowercase. `Café` typed with a combining accent equals
//!   `Café` stored precomposed, and `ÜBER` equals `über` (SQLite's own `lower()` only handles
//!   ASCII). Paths, pins, launch counts and the size pass compare with it, so `résumé` and
//!   `resume` stay two files.
//! - [`search_key`] (matching): [`key`] with accents removed, so `cafe` finds `Café` and `uber`
//!   finds `Über`. Query terms, the FTS `name` column ([`fts_name`]), the `tachyon_match` SQL
//!   function, ranking and highlighting use it.

use rusqlite::functions::FunctionFlags;
use rusqlite::Connection;
use unicode_normalization::UnicodeNormalization;

/// `tachyon_meta` key recording which form `tachyon_fts.name` holds.
pub const FTS_FORM_KEY: &str = "fts_name_form";
/// Value of [`FTS_FORM_KEY`] from F11: names NFC, case and accents kept. Superseded.
pub const FTS_FORM_NFC: &str = "nfc1";
/// Current value of [`FTS_FORM_KEY`]: every FTS name is [`fts_name`] (the search key).
pub const FTS_FORM_SEARCH: &str = "search2";

/// Returns true when `c` is a Unicode combining mark.
#[inline]
pub fn is_combining_mark(c: char) -> bool {
    unicode_normalization::char::is_combining_mark(c)
}

/// Returns `s` in Unicode normalization form C.
pub fn nfc(s: &str) -> String {
    s.nfc().collect()
}

/// Comparison key: NFC, then Unicode lowercase.
pub fn key(s: &str) -> String {
    if s.is_ascii() {
        return s.to_ascii_lowercase();
    }
    nfc(s).to_lowercase()
}

/// Matching key: [`key`] without combining marks (accents). Letters with no decomposition
/// (`ß`, `ø`, `æ`, `ł`) are left as they are.
pub fn search_key(s: &str) -> String {
    // Most names are ASCII: no accents to drop, nothing to normalize. This runs per row inside
    // SQL (`tachyon_match`), so the fast path keeps scans inside the 15 ms budget.
    if s.is_ascii() {
        return s.to_ascii_lowercase();
    }
    let base: String = s.nfd().filter(|c| !is_combining_mark(*c)).collect();
    key(&base)
}

/// Zero-copy when `s` is already lowercase ASCII, otherwise allocates the folded search key.
pub fn search_key_cow(s: &str) -> std::borrow::Cow<'_, str> {
    if s.is_ascii() && !s.bytes().any(|b| b.is_ascii_uppercase()) {
        std::borrow::Cow::Borrowed(s)
    } else {
        std::borrow::Cow::Owned(search_key(s))
    }
}

/// The text written to `tachyon_fts.name`: the [`search_key`] of the file name, so a trigram
/// `MATCH` on a search term finds names regardless of case and accents. Display names come from
/// `tachyon_files.name`, never from here.
pub fn fts_name(s: &str) -> String {
    search_key(s)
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
        |ctx| match ctx.get_raw(0) {
            rusqlite::types::ValueRef::Null => Ok(None),
            raw => {
                let s = raw.as_str()?;
                Ok(Some(key(s)))
            }
        },
    )?;
    conn.create_scalar_function(
        "tachyon_match",
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| match ctx.get_raw(0) {
            rusqlite::types::ValueRef::Null => Ok(None),
            raw => {
                let s = raw.as_str()?;
                Ok(Some(search_key(s)))
            }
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
    fn search_key_drops_accents_and_key_keeps_them() {
        assert_eq!(search_key("Café_Über"), "cafe_uber");
        assert_eq!(search_key("Cafe\u{301}"), "cafe");
        assert_eq!(
            search_key("Straße Øre"),
            "straße øre",
            "no decomposition, kept"
        );
        assert_eq!(search_key("日本語"), "日本語");
        assert_ne!(key("résumé"), key("resume"), "identity keeps them apart");
        let conn = Connection::open_in_memory().unwrap();
        register(&conn).unwrap();
        let got: String = conn
            .query_row("SELECT tachyon_match('ÉLAN Vital')", [], |r| r.get(0))
            .unwrap();
        assert_eq!(got, "elan vital");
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
