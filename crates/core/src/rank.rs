//! Deterministic ranking for Tachyon results.
//!
//! `cmp_ranked` compares these signals in order.
//!
//! 1. pinned for this query
//! 2. match tier, with exact and prefix matches sharing a bucket
//! 3. program boost, only for queries of 4 characters or fewer
//! 4. frecency, higher first
//! 5. `cmp_hits`: tier, shorter path, newer `mtime`, `dir` before `file`, `(volume_id, frn)`
//!
//! Matching uses `fold::search_key` to normalize case and accents.

use std::cmp::Ordering;

use crate::fold;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MatchTier {
    Exact = 0,
    Prefix = 1,
    WordStart = 2,
    Substring = 3,
    Acronym = 4,
    Typo = 5,
    Subsequence = 6,
    Path = 7,
}

impl MatchTier {
    /// Coarse bucket used by the first ranking comparison.
    pub fn bucket(self) -> u8 {
        match self {
            Self::Exact | Self::Prefix => 0,
            tier => tier as u8 - 1,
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
    score_name_folded(name, &fold::search_key(name), &q)
}

pub(crate) fn score_name_folded(name: &str, folded: &str, q: &str) -> Option<MatchTier> {
    let tier = score_folded(folded, q)?;
    let ascii = name.is_ascii();
    if tier == MatchTier::Substring
        && word_starts(name).any(|(idx, _)| {
            if ascii {
                folded[idx..].starts_with(q)
            } else {
                fold::search_key(&name[idx..]).starts_with(q)
            }
        })
    {
        return Some(MatchTier::WordStart);
    }
    Some(tier)
}

pub fn score_folded(n: &str, q: &str) -> Option<MatchTier> {
    if n == q {
        return Some(MatchTier::Exact);
    }
    if n.starts_with(q) {
        return Some(MatchTier::Prefix);
    }
    let mut matches = n.match_indices(q).peekable();
    matches.peek()?;
    for (idx, _) in matches {
        let prev = n[..idx].chars().next_back();
        if prev.is_some_and(|c| !c.is_alphanumeric()) {
            return Some(MatchTier::WordStart);
        }
    }
    Some(MatchTier::Substring)
}

/// Scores literal matches first, followed by acronyms, typos and subsequences.
pub fn score_fuzzy(name: &str, query: &str) -> Option<MatchTier> {
    let q = fold::search_key(query.trim());
    FuzzyTerm::new(&q).score(name, &fold::search_key(name))
}

pub(crate) struct FuzzyTerm<'a> {
    pub(crate) folded: &'a str,
    chars: Vec<char>,
}

impl<'a> FuzzyTerm<'a> {
    pub(crate) fn new(folded: &'a str) -> Self {
        Self {
            folded,
            chars: folded.chars().filter(|c| !c.is_whitespace()).collect(),
        }
    }

    pub(crate) fn score(&self, name: &str, folded_name: &str) -> Option<MatchTier> {
        if self.folded.is_empty() {
            return None;
        }
        if let Some(tier) = score_name_folded(name, folded_name, self.folded) {
            return Some(tier);
        }
        if self.chars.len() < 2 {
            return None;
        }
        if name.is_ascii() {
            if is_subsequence_of(
                word_starts(name).map(|(_, c)| c.to_ascii_lowercase()),
                &self.chars,
            ) {
                return Some(MatchTier::Acronym);
            }
        } else if is_subsequence_of(word_initials(name).into_iter(), &self.chars) {
            return Some(MatchTier::Acronym);
        }
        let stem = folded_name
            .rsplit_once('.')
            .filter(|(stem, _)| !stem.is_empty())
            .map_or(folded_name, |(stem, _)| stem);
        let edits = match self.chars.len() {
            0..=3 => 0,
            4..=7 => 1,
            _ => 2,
        };
        if edits > 0 && matches_typo(name, stem, &self.chars, edits) {
            return Some(MatchTier::Typo);
        }
        (self.chars.len() * 2 >= stem.chars().count()
            && is_subsequence_of(folded_name.chars(), &self.chars))
        .then_some(MatchTier::Subsequence)
    }
}

/// Recognizes common extensions in folded query terms.
pub fn is_common_extension(term: &str) -> bool {
    matches!(
        term,
        "pdf"
            | "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "svg"
            | "doc"
            | "docx"
            | "xls"
            | "xlsx"
            | "ppt"
            | "pptx"
            | "txt"
            | "md"
            | "csv"
            | "json"
            | "toml"
            | "yaml"
            | "yml"
            | "xml"
            | "html"
            | "css"
            | "js"
            | "ts"
            | "rs"
            | "py"
            | "go"
            | "zip"
            | "7z"
            | "rar"
            | "mp3"
            | "mp4"
            | "mov"
            | "mkv"
            | "wav"
            | "exe"
            | "msi"
            | "ps1"
            | "bat"
            | "sh"
            | "log"
            | "sql"
            | "sqlite"
    )
}

/// Initial letters of words separated by punctuation, case changes or digits.
pub fn word_initials(name: &str) -> Vec<char> {
    let mut initials = Vec::new();
    for (_, c) in word_starts(name) {
        if c.is_ascii() {
            initials.push(c.to_ascii_lowercase());
        } else {
            initials.extend(fold::search_key(c.encode_utf8(&mut [0; 4])).chars());
        }
    }
    initials
}

fn word_starts(name: &str) -> impl Iterator<Item = (usize, char)> + '_ {
    let mut prev = ' ';
    name.char_indices().filter(move |&(idx, c)| {
        if fold::is_combining_mark(c) {
            return false;
        }
        let p = std::mem::replace(&mut prev, c);
        c.is_alphanumeric()
            && (!p.is_alphanumeric()
                || p.is_alphabetic() != c.is_alphabetic()
                || (c.is_uppercase()
                    && (p.is_lowercase()
                        || name[idx + c.len_utf8()..]
                            .chars()
                            .next()
                            .is_some_and(char::is_lowercase))))
    })
}

fn is_subsequence_of(mut hay: impl Iterator<Item = char>, q: &[char]) -> bool {
    q.iter().all(|&qc| hay.any(|h| h == qc))
}

fn matches_typo(name: &str, stem: &str, q: &[char], edits: usize) -> bool {
    let close = |s: &str| {
        if s.len() + edits < q.len() {
            return false;
        }
        let mut stack = ['\0'; 64];
        let heap: Vec<char>;
        let chars: &[char] = if s.len() <= stack.len() {
            let mut len = 0;
            for c in s.chars() {
                stack[len] = c;
                len += 1;
            }
            &stack[..len]
        } else {
            heap = s.chars().collect();
            &heap
        };
        let len = chars.len();
        if len.abs_diff(q.len()) > edits {
            return false;
        }
        if chars[0] != q[0] && (chars[0] != q[1] || chars[1] != q[0]) {
            return false;
        }
        let distance = edit_distance(chars, q, edits);
        let max_len = len.max(q.len());
        distance <= edits && (max_len - distance) * 100 >= max_len * 72
    };
    if close(stem) {
        return true;
    }
    let mut starts = word_starts(name).map(|(idx, _)| idx).peekable();
    while let Some(start) = starts.next() {
        let end = starts.peek().copied().unwrap_or(name.len());
        let token = name[start..end]
            .trim_end_matches(|c: char| !c.is_alphanumeric() && !fold::is_combining_mark(c));
        if close(&fold::search_key_cow(token)) {
            return true;
        }
    }
    false
}

fn edit_distance(a: &[char], b: &[char], max: usize) -> usize {
    // Each row covers only columns at most `max` edits from the diagonal.
    const WIDTH: usize = 5;
    let outside = max + 1;
    let mut rows = [[outside; WIDTH]; 4];
    for j in 0..=max.min(b.len()) {
        rows[0][max + j] = j;
    }
    for i in 1..=a.len() {
        let mut row = [outside; WIDTH];
        let prev = &rows[(i - 1) % rows.len()];
        for j in i.saturating_sub(max)..=(i + max).min(b.len()) {
            let k = j + max - i;
            if j == 0 {
                row[k] = i;
                continue;
            }
            let mut cost = prev[k] + usize::from(a[i - 1] != b[j - 1]);
            if k > 0 {
                cost = cost.min(row[k - 1] + 1);
            }
            if k < 2 * max {
                cost = cost.min(prev[k + 1] + 1);
            }
            if i >= 2 && j >= 2 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                cost = cost.min(rows[(i - 2) % rows.len()][k] + 1);
            }
            // Check for one inserted or deleted character between the swapped letters.
            if max == 2 && i >= 2 && j >= 3 && k > 0 && a[i - 1] == b[j - 3] && a[i - 2] == b[j - 1]
            {
                cost = cost.min(rows[(i - 2) % rows.len()][k - 1] + 2);
            }
            if max == 2
                && i >= 3
                && j >= 2
                && a[i - 1] == b[j - 2]
                && a[i - 3] == b[j - 1]
                && k < 2 * max
            {
                cost = cost.min(rows[(i - 3) % rows.len()][k + 1] + 2);
            }
            row[k] = cost;
        }
        rows[i % rows.len()] = row;
    }
    rows[a.len() % rows.len()][b.len() + max - a.len()]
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
    fn subsequence_requires_order_and_half_the_stem() {
        assert_eq!(
            score_fuzzy("kotonoha.png", "ktnh"),
            Some(MatchTier::Subsequence)
        );
        assert_eq!(score_fuzzy("kotonoha.png", "hnk"), None);
        assert_eq!(score_fuzzy("kotonoha.png", "knh"), None);
        assert_eq!(score_fuzzy("αβγδεζη.txt", "αγζ"), None);
        assert_eq!(
            score_fuzzy("αβγδεζη.txt", "αγδζ"),
            Some(MatchTier::Subsequence)
        );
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
    fn literal_tiers_rank_above_relaxed_tiers() {
        assert_eq!(MatchTier::Exact.bucket(), MatchTier::Prefix.bucket());
        assert!(MatchTier::Prefix.bucket() < MatchTier::WordStart.bucket());
        assert!(MatchTier::WordStart.bucket() < MatchTier::Substring.bucket());
        assert!(MatchTier::Substring.bucket() < MatchTier::Acronym.bucket());
        assert!(MatchTier::Acronym.bucket() < MatchTier::Typo.bucket());
        assert!(MatchTier::Typo.bucket() < MatchTier::Subsequence.bucket());
        assert!(MatchTier::Subsequence.bucket() < MatchTier::Path.bucket());
    }

    #[test]
    fn vague_terms_span_separators_and_camel_case() {
        assert_eq!(
            score_name("myBudget.xlsx", "budget"),
            Some(MatchTier::WordStart)
        );
        assert_eq!(
            score_name("parseHTTPServer.rs", "server"),
            Some(MatchTier::WordStart)
        );
        for (name, query) in [
            ("my_budget_2025.xlsx", "budget2025"),
            ("package.json", "pkgjs"),
            ("README.md", "rmd"),
        ] {
            assert_eq!(score_fuzzy(name, query), Some(MatchTier::Subsequence));
        }
        assert_eq!(score_fuzzy("my_budget_2025.xlsx", "mb25"), None);
        assert_eq!(score_fuzzy("tachyon", "tyn"), None);
    }

    #[test]
    fn typos_match_stems_and_words_within_the_edit_budget() {
        for (name, query) in [
            ("tachyon.exe", "tacyon"),
            ("annual_report-resume.pdf", "resuem"),
            ("openDocument.txt", "documnt"),
            ("resume.pdf", "resumex"),
            ("resume.pdf", "resune"),
            ("resume.pdf", "ersume"),
            ("document", "doxumemt"),
            ("zyacdefgh", "zaxycdefgh"),
            ("zaxycdefgh", "zyacdefgh"),
        ] {
            assert_eq!(
                score_fuzzy(name, query),
                Some(MatchTier::Typo),
                "{name} / {query}"
            );
        }
        assert_eq!(score_fuzzy("resume.pdf", "remune"), None);
        assert_eq!(score_fuzzy("resume.pdf", "xsu"), None);
        assert_eq!(score_fuzzy("bat", "cat"), None);
        assert_eq!(score_fuzzy("resume.pdf", "xesume"), None);
        assert_eq!(score_fuzzy("document", "documxt"), None);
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
