//! Deterministic ranking for Tachyon results.
//!
//! Tier precedence: `Exact` > `Prefix` > `WordStart` > `Substring`.
//! Tie-breaks: shorter path ascending, more recent `mtime` descending, `dir` before `file`,
//! then `(volume_id, frn)` ascending. Unicode names fold via `.to_lowercase()`.

use std::cmp::Ordering;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MatchTier {
    Exact = 0,
    Prefix = 1,
    WordStart = 2,
    Substring = 3,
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

pub fn score_name(name: &str, query: &str) -> Option<MatchTier> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return None;
    }
    let n = name.to_lowercase();
    if n == q {
        return Some(MatchTier::Exact);
    }
    if n.starts_with(&q) {
        return Some(MatchTier::Prefix);
    }
    for (idx, _) in n.match_indices(&q) {
        if idx == 0 {
            return Some(MatchTier::Prefix);
        }
        let prev = n[..idx].chars().next_back();
        if prev.is_some_and(|c| !c.is_alphanumeric()) {
            return Some(MatchTier::WordStart);
        }
    }
    if n.contains(&q) {
        return Some(MatchTier::Substring);
    }
    None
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

#[cfg(test)]
mod tests {
    use super::*;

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
    }
}
