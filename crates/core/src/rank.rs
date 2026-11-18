//! Deterministic ranking for Tachyon results.
//!
//! Tiers: `Exact`, `Prefix`, `WordStart`, `Acronym`, `Substring`, `Subsequence`. The comparator
//! (`cmp_ranked`) decides in this order, first difference wins:
//!
//! 1. pinned for this query
//! 2. tier bucket: {Exact, Prefix} < {WordStart, Acronym} < Substring < Subsequence
//! 3. program boost, only for queries of 4 characters or fewer
//! 4. frecency, higher first
//! 5. `cmp_hits`: tier, shorter path, newer `mtime`, `dir` before `file`, `(volume_id, frn)`
//!
//! Names fold with `fold::search_key` (NFC, Unicode lowercase, accents removed). Acronym and Subsequence are computed
//! only for candidates the caller already holds (programs, ledger entries, fetched rows). The
//! trigram index cannot find them across the whole index.

use std::cmp::Ordering;

use crate::fold;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MatchTier {
    Exact = 0,
    Prefix = 1,
    WordStart = 2,
    Acronym = 3,
    Substring = 4,
    Subsequence = 5,
}

impl MatchTier {
    /// Coarse bucket used by the first ranking comparison.
    pub fn bucket(self) -> u8 {
        match self {
            Self::Exact | Self::Prefix => 0,
            Self::WordStart | Self::Acronym => 1,
            Self::Substring => 2,
            Self::Subsequence => 3,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub volume_id: i64,
    pub frn: i64,
    pub name: String,
    pub path: String,
    pub kind: String,
    pub size: Option<i64>,
    pub mtime: Option<i64>,
    pub tier: MatchTier,
}

/// Substring tiers only: `Exact`, `Prefix`, `WordStart`, `Substring`.
pub fn score_name(name: &str, query: &str) -> Option<MatchTier> {
    let q = fold::search_key(query.trim());
    if q.is_empty() {
        return None;
    }
    score_folded(&fold::search_key(name), &q)
}

pub fn score_folded(n: &str, q: &str) -> Option<MatchTier> {
    if n == q {
        return Some(MatchTier::Exact);
    }
    if n.starts_with(q) {
        return Some(MatchTier::Prefix);
    }
    for (idx, _) in n.match_indices(q) {
        let prev = n[..idx].chars().next_back();
        if prev.is_some_and(|c| !c.is_alphanumeric()) {
            return Some(MatchTier::WordStart);
        }
    }
    if n.contains(q) {
        return Some(MatchTier::Substring);
    }
    None
}

/// Substring tiers, then `Acronym`, then `Subsequence`. Queries shorter than 2 characters never
/// match fuzzily.
pub fn score_fuzzy(name: &str, query: &str) -> Option<MatchTier> {
    if let Some(t) = score_name(name, query) {
        return Some(t);
    }
    let q: Vec<char> = fold::search_key(query.trim())
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if q.len() < 2 {
        return None;
    }
    if is_acronym(name, &q) {
        return Some(MatchTier::Acronym);
    }
    if is_subsequence(&fold::search_key(name), &q) {
        return Some(MatchTier::Subsequence);
    }
    None
}

/// Initial letter of every word. Words split on non-alphanumerics, on lower-to-upper case
/// changes and between letters and digits.
pub fn word_initials(name: &str) -> Vec<char> {
    let mut out = Vec::new();
    let mut prev: Option<char> = None;
    for c in fold::nfc(name).chars() {
        let starts = match prev {
            None => c.is_alphanumeric(),
            Some(p) if !p.is_alphanumeric() => c.is_alphanumeric(),
            Some(p) => {
                c.is_alphanumeric()
                    && ((p.is_lowercase() && c.is_uppercase())
                        || (p.is_alphabetic() != c.is_alphabetic()))
            }
        };
        if starts {
            out.extend(fold::search_key(c.encode_utf8(&mut [0; 4])).chars());
        }
        prev = Some(c);
    }
    out
}

fn is_acronym(name: &str, q: &[char]) -> bool {
    is_subsequence_of(&word_initials(name), q)
}

fn is_subsequence(folded_name: &str, q: &[char]) -> bool {
    let chars: Vec<char> = folded_name.chars().collect();
    is_subsequence_of(&chars, q)
}

fn is_subsequence_of(hay: &[char], q: &[char]) -> bool {
    let mut it = hay.iter();
    q.iter().all(|qc| it.any(|h| h == qc))
}

/// Per-candidate inputs to the comparator that do not live in `SearchHit`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RankSignals {
    pub pinned: bool,
    pub program: bool,
    pub frecency: f64,
}

/// Comparator over `(hit, signals)`. `boost_programs` is true for queries of 4 characters or
/// fewer.
pub fn cmp_ranked(
    a: (&SearchHit, &RankSignals),
    b: (&SearchHit, &RankSignals),
    boost_programs: bool,
) -> Ordering {
    b.1.pinned
        .cmp(&a.1.pinned)
        .then_with(|| a.0.tier.bucket().cmp(&b.0.tier.bucket()))
        .then_with(|| {
            if boost_programs {
                b.1.program.cmp(&a.1.program)
            } else {
                Ordering::Equal
            }
        })
        .then_with(|| b.1.frecency.total_cmp(&a.1.frecency))
        .then_with(|| cmp_hits(a.0, b.0))
}

/// Comparator for queries with no name term (filter-only): pinned, frecency, newest first.
pub fn cmp_recent(a: (&SearchHit, &RankSignals), b: (&SearchHit, &RankSignals)) -> Ordering {
    b.1.pinned
        .cmp(&a.1.pinned)
        .then_with(|| b.1.frecency.total_cmp(&a.1.frecency))
        .then_with(|| {
            b.0.mtime
                .unwrap_or(i64::MIN)
                .cmp(&a.0.mtime.unwrap_or(i64::MIN))
        })
        .then_with(|| cmp_hits(a.0, b.0))
}

pub fn cmp_hits(a: &SearchHit, b: &SearchHit) -> Ordering {
    a.tier
        .cmp(&b.tier)
        .then_with(|| a.path.len().cmp(&b.path.len()))
        .then_with(|| {
            b.mtime
                .unwrap_or(i64::MIN)
                .cmp(&a.mtime.unwrap_or(i64::MIN))
        })
        .then_with(|| kind_rank(&a.kind).cmp(&kind_rank(&b.kind)))
        .then_with(|| a.volume_id.cmp(&b.volume_id))
        .then_with(|| a.frn.cmp(&b.frn))
}

fn kind_rank(kind: &str) -> u8 {
    match kind {
        "dir" => 0,
        "link" => 1,
        _ => 2,
    }
}

/// Frecency weight: `count * 0.5^(age_days / 14)`.
pub fn frecency(count: i64, last_at: i64, now: i64) -> f64 {
    let age_days = ((now - last_at).max(0) as f64) / 86_400.0;
    (count.max(0) as f64) * 0.5f64.powf(age_days / 14.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(name: &str, path: &str, tier: MatchTier) -> SearchHit {
        SearchHit {
            volume_id: 1,
            frn: path.len() as i64,
            name: name.to_string(),
            path: path.to_string(),
            kind: "file".to_string(),
            size: None,
            mtime: Some(1),
            tier,
        }
    }

    #[test]
    fn exact_beats_prefix_beats_word_start_beats_substring() {
        assert_eq!(score_name("omoi.db", "omoi.db"), Some(MatchTier::Exact));
        assert_eq!(score_name("omoi_notes.md", "omoi"), Some(MatchTier::Prefix));
        assert_eq!(
            score_name("my_omoi_file.txt", "omoi"),
            Some(MatchTier::WordStart)
        );
        assert_eq!(
            score_name("kotonoha.png", "ono"),
            Some(MatchTier::Substring)
        );
        assert_eq!(
            score_name("ÜberCafé.txt", "übercafé"),
            Some(MatchTier::Prefix)
        );
        assert_eq!(
            score_name("Cafe\u{301}.txt", "CAFÉ"),
            Some(MatchTier::Prefix)
        );
    }

    #[test]
    fn acronym_matches_word_starts() {
        assert_eq!(
            score_fuzzy("Visual Studio Code.lnk", "vsc"),
            Some(MatchTier::Acronym)
        );
        assert_eq!(
            score_fuzzy("VisualStudioCode.lnk", "vsc"),
            Some(MatchTier::Acronym)
        );
        assert_eq!(
            score_fuzzy("my-big_file2.txt", "mbf"),
            Some(MatchTier::Acronym)
        );
        assert_eq!(
            score_fuzzy("Visual Studio Code", "vc"),
            Some(MatchTier::Acronym)
        );
    }

    #[test]
    fn subsequence_matches_letters_in_order() {
        assert_eq!(
            score_fuzzy("kotonoha.png", "ktnh"),
            Some(MatchTier::Subsequence)
        );
        assert_eq!(score_fuzzy("kotonoha.png", "hnk"), None);
        assert_eq!(score_fuzzy("abc", "a"), Some(MatchTier::Prefix));
        assert_eq!(score_fuzzy("xbc", "a"), None);
    }

    #[test]
    fn substring_wins_over_fuzzy() {
        assert_eq!(
            score_fuzzy("notepad.exe", "pad"),
            Some(MatchTier::Substring)
        );
    }

    #[test]
    fn buckets_group_tiers() {
        assert_eq!(MatchTier::Exact.bucket(), MatchTier::Prefix.bucket());
        assert_eq!(MatchTier::WordStart.bucket(), MatchTier::Acronym.bucket());
        assert!(MatchTier::Prefix.bucket() < MatchTier::WordStart.bucket());
        assert!(MatchTier::Acronym.bucket() < MatchTier::Substring.bucket());
        assert!(MatchTier::Substring.bucket() < MatchTier::Subsequence.bucket());
    }

    #[test]
    fn comparator_order_pinned_bucket_program_frecency() {
        let sig = RankSignals::default();
        let a = hit("a", r"C:\a", MatchTier::Prefix);
        let b = hit("b", r"C:\bb", MatchTier::Substring);
        // bucket decides when nothing is pinned
        assert_eq!(cmp_ranked((&a, &sig), (&b, &sig), true), Ordering::Less);
        // pin overrides bucket
        let pinned = RankSignals {
            pinned: true,
            ..sig
        };
        assert_eq!(
            cmp_ranked((&a, &sig), (&b, &pinned), true),
            Ordering::Greater
        );
        // program boost only inside the same bucket and only when enabled
        let c = hit("c", r"C:\cccc", MatchTier::Exact);
        let prog = RankSignals {
            program: true,
            ..sig
        };
        assert_eq!(cmp_ranked((&c, &sig), (&a, &prog), true), Ordering::Greater);
        assert_ne!(
            cmp_ranked((&c, &sig), (&a, &prog), false),
            Ordering::Greater
        );
        // frecency, then the old tie-breaks
        let hot = RankSignals {
            frecency: 3.0,
            ..sig
        };
        assert_eq!(cmp_ranked((&c, &sig), (&a, &hot), false), Ordering::Greater);
    }

    #[test]
    fn frecency_halves_every_14_days() {
        let now = 100 * 86_400;
        assert!((frecency(4, now, now) - 4.0).abs() < 1e-9);
        assert!((frecency(4, now - 14 * 86_400, now) - 2.0).abs() < 1e-9);
        assert!((frecency(4, now - 28 * 86_400, now) - 1.0).abs() < 1e-9);
        assert_eq!(frecency(4, now + 100, now), 4.0);
    }
}
