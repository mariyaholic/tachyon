//! Match highlighting and middle-ellipsis paths for the result list (F27).

use std::ops::Range;

use tachyon_core::fold::{self, is_combining_mark};
use tachyon_core::query_lang::QueryPlan;

/// One base character with its combining marks. Folding runs per cluster, so a match found in the
/// folded text maps back to whole clusters of the original name even when folding changes the
/// number of characters (`İ`) or the name is stored decomposed.
struct Cluster {
    start: usize,
    end: usize,
    folded: String,
    word_start: bool,
}

fn clusters(name: &str) -> Vec<Cluster> {
    let mut out: Vec<Cluster> = Vec::new();
    let mut prev_base: Option<char> = None;
    for (i, c) in name.char_indices() {
        if is_combining_mark(c) && !out.is_empty() {
            let last = out.last_mut().expect("non-empty");
            last.end = i + c.len_utf8();
            last.folded = fold::search_key(&name[last.start..last.end]);
            continue;
        }
        let word_start = match prev_base {
            None => c.is_alphanumeric(),
            Some(p) if !p.is_alphanumeric() => c.is_alphanumeric(),
            Some(p) => {
                c.is_alphanumeric()
                    && ((p.is_lowercase() && c.is_uppercase())
                        || (p.is_alphabetic() != c.is_alphabetic()))
            }
        };
        out.push(Cluster {
            start: i,
            end: i + c.len_utf8(),
            folded: fold::search_key(&name[i..i + c.len_utf8()]),
            word_start,
        });
        prev_base = Some(c);
    }
    out
}

/// Byte ranges in `name` to highlight: every matched word and phrase (the occurrence at a word
/// start when there is one), or, for a single-word query that is no substring, the acronym or
/// in-order letters. Ranges are sorted, non-overlapping and on char boundaries.
pub fn match_spans(name: &str, plan: &QueryPlan) -> Vec<Range<usize>> {
    if name.is_empty() {
        return Vec::new();
    }
    if name.is_ascii() {
        return match_spans_ascii(name, plan);
    }
    let cl = clusters(name);
    if cl.is_empty() {
        return Vec::new();
    }
    let mut folded = String::new();
    let mut owner: Vec<usize> = Vec::new();
    for (i, c) in cl.iter().enumerate() {
        folded.push_str(&c.folded);
        owner.extend(std::iter::repeat_n(i, c.folded.len()));
    }

    let mut spans: Vec<Range<usize>> = Vec::new();
    let mut matched_any = false;
    for term in plan.name_terms() {
        if term.is_empty() {
            continue;
        }
        let mut best: Option<(usize, usize)> = None;
        for (s, m) in folded.match_indices(term) {
            let (a, b) = (owner[s], owner[s + m.len() - 1]);
            if best.is_none() {
                best = Some((a, b));
            }
            if cl[a].word_start {
                best = Some((a, b));
                break;
            }
        }
        if let Some((a, b)) = best {
            spans.push(cl[a].start..cl[b].end);
            matched_any = true;
        }
    }

    if !matched_any && plan.words.len() == 1 && plan.phrases.is_empty() {
        let q: Vec<char> = plan.words[0]
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if q.len() >= 2 {
            if let Some(idx) = acronym_clusters(&cl, &q).or_else(|| subsequence_clusters(&cl, &q)) {
                spans.extend(idx.into_iter().map(|i| cl[i].start..cl[i].end));
            }
        }
    }
    merge(spans)
}

fn is_ascii_word_start(bytes: &[u8], i: usize) -> bool {
    let b = bytes[i];
    if !b.is_ascii_alphanumeric() {
        return false;
    }
    if i == 0 {
        return true;
    }
    let p = bytes[i - 1];
    !p.is_ascii_alphanumeric()
        || (p.is_ascii_lowercase() && b.is_ascii_uppercase())
        || (p.is_ascii_alphabetic() != b.is_ascii_alphabetic())
}

fn match_spans_ascii(name: &str, plan: &QueryPlan) -> Vec<Range<usize>> {
    let bytes = name.as_bytes();
    let folded = fold::search_key_cow(name);
    let mut spans: Vec<Range<usize>> = Vec::new();
    let mut matched_any = false;
    for term in plan.name_terms() {
        if term.is_empty() || !term.is_ascii() {
            continue;
        }
        let mut best: Option<Range<usize>> = None;
        for (s, m) in folded.match_indices(term) {
            let range = s..s + m.len();
            if best.is_none() {
                best = Some(range.clone());
            }
            if is_ascii_word_start(bytes, s) {
                best = Some(range);
                break;
            }
        }
        if let Some(range) = best {
            spans.push(range);
            matched_any = true;
        }
    }

    if !matched_any && plan.words.len() == 1 && plan.phrases.is_empty() && plan.words[0].is_ascii()
    {
        let q: Vec<u8> = plan.words[0]
            .bytes()
            .filter(|b| !b.is_ascii_whitespace())
            .collect();
        if q.len() >= 2 {
            let fb = folded.as_bytes();
            let mut hits = Vec::with_capacity(q.len());
            let mut pos = 0usize;
            let mut ok = true;
            for &qb in &q {
                let found = (pos..fb.len()).find(|&i| is_ascii_word_start(bytes, i) && fb[i] == qb);
                if let Some(i) = found {
                    hits.push(i..i + 1);
                    pos = i + 1;
                } else {
                    ok = false;
                    break;
                }
            }
            if ok {
                spans.extend(hits);
            } else {
                hits.clear();
                let mut pos = 0usize;
                let mut ok = true;
                for &qb in &q {
                    if let Some(rel) = fb[pos..].iter().position(|&b| b == qb) {
                        let i = pos + rel;
                        hits.push(i..i + 1);
                        pos = i + 1;
                    } else {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    spans.extend(hits);
                }
            }
        }
    }
    merge(spans)
}

fn acronym_clusters(cl: &[Cluster], q: &[char]) -> Option<Vec<usize>> {
    let mut hits = Vec::new();
    let mut it = cl.iter().enumerate().filter(|(_, c)| c.word_start);
    for qc in q {
        let (i, _) = it.find(|(_, c)| c.folded.starts_with(*qc))?;
        hits.push(i);
    }
    Some(hits)
}

fn subsequence_clusters(cl: &[Cluster], q: &[char]) -> Option<Vec<usize>> {
    let mut hits = Vec::new();
    let mut it = cl.iter().enumerate();
    for qc in q {
        let (i, _) = it.find(|(_, c)| c.folded.starts_with(*qc))?;
        hits.push(i);
    }
    Some(hits)
}

fn merge(mut spans: Vec<Range<usize>>) -> Vec<Range<usize>> {
    spans.sort_by_key(|r| (r.start, r.end));
    let mut out: Vec<Range<usize>> = Vec::new();
    for s in spans {
        match out.last_mut() {
            Some(last) if s.start <= last.end => last.end = last.end.max(s.end),
            _ => out.push(s),
        }
    }
    out
}

/// Shortens `path` to at most `max_chars` characters. Keeps the drive or share root and the last
/// two components and replaces what lies between with `…`. When even that is too long, keeps one
/// component, then the tail of the path.
pub fn ellipsize_middle(path: &str, max_chars: usize) -> String {
    let len = |s: &str| s.chars().count();
    if len(path) <= max_chars {
        return path.to_string();
    }
    let (root, rest) = split_root(path);
    let comps: Vec<&str> = rest.split(['\\', '/']).filter(|c| !c.is_empty()).collect();
    if comps.len() > 2 {
        let two = format!(
            "{root}…\\{}\\{}",
            comps[comps.len() - 2],
            comps[comps.len() - 1]
        );
        if len(&two) <= max_chars {
            return two;
        }
    }
    if comps.len() > 1 {
        let one = format!("{root}…\\{}", comps[comps.len() - 1]);
        if len(&one) <= max_chars {
            return one;
        }
    }
    let chars: Vec<char> = path.chars().collect();
    let keep = max_chars.saturating_sub(1);
    let tail: String = chars[chars.len() - keep.min(chars.len())..]
        .iter()
        .collect();
    format!("…{tail}")
}

/// `("C:\\", rest)` or `("\\\\server\\share\\", rest)`; `("", path)` for relative paths.
fn split_root(path: &str) -> (String, &str) {
    let b = path.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        let rest = path[2..].trim_start_matches(['\\', '/']);
        return (format!("{}\\", &path[..2]), rest);
    }
    if let Some(unc) = path.strip_prefix("\\\\") {
        let mut parts = unc.splitn(3, ['\\', '/']);
        let (server, share, rest) = (
            parts.next().unwrap_or(""),
            parts.next().unwrap_or(""),
            parts.next().unwrap_or(""),
        );
        return (format!("\\\\{server}\\{share}\\"), rest);
    }
    if path.starts_with(['/', '\\']) {
        return ("\\".to_string(), path.trim_start_matches(['/', '\\']));
    }
    (String::new(), path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tachyon_core::query_lang::parse;

    fn texts(name: &str, q: &str) -> Vec<String> {
        match_spans(name, &parse(q))
            .into_iter()
            .map(|r| name[r].to_string())
            .collect()
    }

    #[test]
    fn highlights_each_word_once_preferring_word_starts() {
        assert_eq!(
            texts("my_report_final.pdf", "report final"),
            vec!["report", "final"]
        );
        assert_eq!(texts("xreport report.txt", "report"), vec!["report"]);
        let spans = match_spans("xreport report.txt", &parse("report"));
        assert_eq!(spans, vec![8..14], "second occurrence starts a word");
        assert_eq!(texts("Alpha Beta", "beta alpha"), vec!["Alpha", "Beta"]);
    }

    #[test]
    fn phrase_and_case_folding() {
        assert_eq!(
            texts("The Quick  Fox", "\"quick  fox\""),
            vec!["Quick  Fox"]
        );
        assert_eq!(texts("ÜBER Café", "über"), vec!["ÜBER"]);
    }

    #[test]
    fn decomposed_names_map_to_whole_clusters() {
        let name = "Cafe\u{301}_menu";
        let spans = match_spans(name, &parse("café"));
        assert_eq!(spans, vec![0..6]);
        assert!(name.is_char_boundary(spans[0].end));
    }

    #[test]
    fn folding_that_changes_length_stays_on_boundaries() {
        let name = "İstanbul";
        let spans = match_spans(name, &parse("stan"));
        assert_eq!(texts(name, "stan"), vec!["stan"]);
        for s in spans {
            assert!(name.is_char_boundary(s.start) && name.is_char_boundary(s.end));
        }
    }

    #[test]
    fn acronym_and_subsequence_highlight_letters() {
        assert_eq!(texts("Visual Studio Code", "vsc"), vec!["V", "S", "C"]);
        assert_eq!(texts("kotonoha", "ktnh"), vec!["k", "t", "n", "h"]);
        assert!(texts("abc", "zz").is_empty());
    }

    #[test]
    fn adjacent_spans_merge() {
        assert_eq!(match_spans("abcdef", &parse("abc def")), vec![0..6]);
    }

    #[test]
    fn negations_and_filters_do_not_highlight() {
        assert!(texts("notes.txt", "-draft ext:txt").is_empty());
    }

    #[test]
    fn ellipsis_keeps_root_and_last_two_components() {
        let p = r"C:\Users\someone\Documents\Projects\tachyon\src\main.rs";
        assert_eq!(ellipsize_middle(p, 80), p);
        assert_eq!(ellipsize_middle(p, 30), r"C:\…\src\main.rs");
        assert_eq!(
            ellipsize_middle(r"\\nas\share\a\b\c\d.txt", 22),
            r"\\nas\share\…\c\d.txt"
        );
    }

    #[test]
    fn ellipsis_degrades_for_tight_widths() {
        let p = r"C:\Users\someone\Documents\Projects\tachyon\src\main.rs";
        assert_eq!(ellipsize_middle(p, 12), r"C:\…\main.rs");
        let out = ellipsize_middle(p, 8);
        assert_eq!(out.chars().count(), 8);
        assert!(out.starts_with('…') && out.ends_with("main.rs"));
        assert_eq!(ellipsize_middle(r"C:\a.txt", 3).chars().count(), 3);
    }
}
