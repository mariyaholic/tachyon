//! Query operator parser (F05, F21). `parse` never fails: a token whose operator value is
//! malformed becomes a plain name word.
//!
//! | Syntax | Meaning |
//! |---|---|
//! | `word` | name contains word (all words must match) |
//! | `"two words"` | name contains the exact phrase |
//! | `-word`, `-"two words"` | name must not contain it |
//! | `ext:pdf;docx` | extension in list |
//! | `kind:file`, `kind:dir` | kind |
//! | token with `\` or `/` | path contains the fragment |
//! | `size:>100mb`, `size:<1kb`, `size:10mb..1gb`, `size:512` | size range, base 1024 |
//! | `dm:today`, `yesterday`, `week`, `month`, `2026`, `2026-10`, `2026-10-03`, `>2026-10-01` | modified range, local time |
//! | `hidden:yes` | include hidden and system entries |

use chrono::{Duration, Local, NaiveDate, TimeZone};

use crate::fold;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KindFilter {
    File,
    Dir,
}

/// Inclusive bounds; `None` is open.
pub type Range = (Option<i64>, Option<i64>);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueryPlan {
    /// Folded name words, in input order.
    pub words: Vec<String>,
    /// Folded exact phrases.
    pub phrases: Vec<String>,
    /// Folded terms the name must not contain.
    pub negs: Vec<String>,
    /// Folded extensions without a dot.
    pub exts: Vec<String>,
    pub kind: Option<KindFilter>,
    /// Folded path fragments with `\` separators.
    pub path_frags: Vec<String>,
    pub size: Option<Range>,
    pub mtime: Option<Range>,
    /// `hidden:yes` seen.
    pub hidden: bool,
}

impl QueryPlan {
    /// Positive name terms (words then phrases).
    pub fn name_terms(&self) -> impl Iterator<Item = &str> {
        self.words
            .iter()
            .chain(self.phrases.iter())
            .map(String::as_str)
    }

    /// The longest positive name term, if any (ties go to the first).
    pub fn longest_term(&self) -> Option<&str> {
        let mut best: Option<&str> = None;
        for t in self.name_terms() {
            if best.is_none_or(|b| t.chars().count() > b.chars().count()) {
                best = Some(t);
            }
        }
        best
    }

    /// The term that drives the FTS lookup: the longest one with 3 or more characters.
    pub fn fts_term(&self) -> Option<&str> {
        self.longest_term().filter(|t| t.chars().count() >= 3)
    }

    pub fn has_name_terms(&self) -> bool {
        !self.words.is_empty() || !self.phrases.is_empty()
    }

    /// True when only name terms and negations are present (no metadata operators).
    pub fn is_name_only(&self) -> bool {
        self.exts.is_empty()
            && self.kind.is_none()
            && self.path_frags.is_empty()
            && self.size.is_none()
            && self.mtime.is_none()
    }

    /// True when the query has nothing to match on.
    pub fn is_empty(&self) -> bool {
        !self.has_name_terms()
            && self.negs.is_empty()
            && self.exts.is_empty()
            && self.kind.is_none()
            && self.path_frags.is_empty()
            && self.size.is_none()
            && self.mtime.is_none()
    }
}

/// Local-time context for the `dm:` operator. `offset_secs: None` uses the machine's zone.
#[derive(Debug, Clone, Copy)]
pub struct DateCtx {
    pub today: NaiveDate,
    pub offset_secs: Option<i32>,
}

impl DateCtx {
    pub fn now() -> Self {
        Self {
            today: Local::now().date_naive(),
            offset_secs: None,
        }
    }

    pub fn fixed(today: NaiveDate, offset_secs: i32) -> Self {
        Self {
            today,
            offset_secs: Some(offset_secs),
        }
    }

    fn start_of(&self, day: NaiveDate) -> i64 {
        let midnight = day.and_hms_opt(0, 0, 0).expect("midnight is valid");
        match self.offset_secs {
            Some(off) => midnight.and_utc().timestamp() - i64::from(off),
            None => Local
                .from_local_datetime(&midnight)
                .earliest()
                .map_or_else(|| midnight.and_utc().timestamp(), |d| d.timestamp()),
        }
    }

    /// Range covering `first..=last` whole days.
    fn days(&self, first: NaiveDate, last: NaiveDate) -> Range {
        (
            Some(self.start_of(first)),
            Some(self.start_of(last + Duration::days(1)) - 1),
        )
    }
}

pub fn parse(input: &str) -> QueryPlan {
    parse_with(input, &DateCtx::now())
}

pub fn parse_with(input: &str, date: &DateCtx) -> QueryPlan {
    let mut plan = QueryPlan::default();
    for tok in tokenize(input) {
        match tok {
            Tok::Phrase { neg, text } => {
                let f = fold::search_key(&text);
                if f.is_empty() {
                    continue;
                }
                if neg {
                    plan.negs.push(f);
                } else {
                    plan.phrases.push(f);
                }
            }
            Tok::Bare { neg: true, text } => {
                let f = fold::search_key(&text);
                if !f.is_empty() {
                    plan.negs.push(f);
                }
            }
            Tok::Bare { neg: false, text } => apply_bare(&mut plan, &text, date),
        }
    }
    plan
}

enum Tok {
    Phrase { neg: bool, text: String },
    Bare { neg: bool, text: String },
}

fn tokenize(input: &str) -> Vec<Tok> {
    let chars: Vec<char> = input.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_whitespace() {
            i += 1;
            continue;
        }
        let mut neg = false;
        if chars[i] == '-' && i + 1 < chars.len() && !chars[i + 1].is_whitespace() {
            neg = true;
            i += 1;
        }
        if chars[i] == '"' {
            i += 1;
            let start = i;
            while i < chars.len() && chars[i] != '"' {
                i += 1;
            }
            let text: String = chars[start..i].iter().collect();
            if i < chars.len() {
                i += 1;
            }
            out.push(Tok::Phrase { neg, text });
        } else {
            let start = i;
            while i < chars.len() && !chars[i].is_whitespace() {
                i += 1;
            }
            let text: String = chars[start..i].iter().collect();
            out.push(Tok::Bare { neg, text });
        }
    }
    out
}

fn apply_bare(plan: &mut QueryPlan, text: &str, date: &DateCtx) {
    if let Some((key, value)) = text.split_once(':') {
        if apply_operator(plan, &key.to_ascii_lowercase(), value, date) {
            return;
        }
    }
    if text.contains(['\\', '/']) {
        let frag = fold::search_key(text).replace('/', "\\");
        if !frag.is_empty() {
            plan.path_frags.push(frag);
        }
        return;
    }
    let f = fold::search_key(text);
    if !f.is_empty() {
        plan.words.push(f);
    }
}

fn apply_operator(plan: &mut QueryPlan, key: &str, value: &str, date: &DateCtx) -> bool {
    match key {
        "ext" => {
            let exts: Vec<String> = value
                .split(';')
                .map(|e| fold::search_key(e.trim().trim_start_matches('.')))
                .filter(|e| !e.is_empty())
                .collect();
            if exts.is_empty() {
                return false;
            }
            plan.exts.extend(exts);
            true
        }
        "kind" => match value.to_ascii_lowercase().as_str() {
            "file" => {
                plan.kind = Some(KindFilter::File);
                true
            }
            "dir" => {
                plan.kind = Some(KindFilter::Dir);
                true
            }
            _ => false,
        },
        "size" => match parse_size(value) {
            Some(r) => {
                plan.size = Some(r);
                true
            }
            None => false,
        },
        "dm" => match parse_date(value, date) {
            Some(r) => {
                plan.mtime = Some(r);
                true
            }
            None => false,
        },
        "hidden" => match value.to_ascii_lowercase().as_str() {
            "yes" | "true" | "1" => {
                plan.hidden = true;
                true
            }
            "no" | "false" | "0" => {
                plan.hidden = false;
                true
            }
            _ => false,
        },
        _ => false,
    }
}

/// `100mb`, `1.5gb`, `512` (bytes). Base 1024.
pub fn parse_size_value(s: &str) -> Option<i64> {
    let s = s.trim().to_ascii_lowercase();
    let split = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    if num.is_empty() {
        return None;
    }
    let mult: f64 = match unit.trim() {
        "" | "b" => 1.0,
        "kb" | "k" => 1024.0,
        "mb" | "m" => 1024.0 * 1024.0,
        "gb" | "g" => 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    let n: f64 = num.parse().ok()?;
    let bytes = n * mult;
    if !bytes.is_finite() || bytes < 0.0 || bytes > i64::MAX as f64 {
        return None;
    }
    Some(bytes.round() as i64)
}

fn parse_size(v: &str) -> Option<Range> {
    if let Some(rest) = v.strip_prefix('>') {
        return Some((Some(parse_size_value(rest)?.checked_add(1)?), None));
    }
    if let Some(rest) = v.strip_prefix('<') {
        return Some((None, Some(parse_size_value(rest)? - 1)));
    }
    if let Some((a, b)) = v.split_once("..") {
        let lo = if a.is_empty() {
            None
        } else {
            Some(parse_size_value(a)?)
        };
        let hi = if b.is_empty() {
            None
        } else {
            Some(parse_size_value(b)?)
        };
        if lo.is_none() && hi.is_none() {
            return None;
        }
        return Some((lo, hi));
    }
    let n = parse_size_value(v)?;
    Some((Some(n), Some(n)))
}

fn parse_date(v: &str, ctx: &DateCtx) -> Option<Range> {
    let today = ctx.today;
    match v.to_ascii_lowercase().as_str() {
        "today" => return Some(ctx.days(today, today)),
        "yesterday" => {
            let y = today - Duration::days(1);
            return Some(ctx.days(y, y));
        }
        "week" => return Some(ctx.days(today - Duration::days(6), today)),
        "month" => return Some(ctx.days(today - Duration::days(29), today)),
        _ => {}
    }
    if let Some(rest) = v.strip_prefix('>') {
        let (_, last) = date_span(rest)?;
        return Some((Some(ctx.start_of(last + Duration::days(1))), None));
    }
    if let Some(rest) = v.strip_prefix('<') {
        let (first, _) = date_span(rest)?;
        return Some((None, Some(ctx.start_of(first) - 1)));
    }
    let (first, last) = date_span(v)?;
    Some(ctx.days(first, last))
}

/// First and last day covered by `2026`, `2026-10` or `2026-10-03`.
fn date_span(s: &str) -> Option<(NaiveDate, NaiveDate)> {
    let parts: Vec<&str> = s.split('-').collect();
    let num = |p: &str| p.parse::<u32>().ok();
    match parts.as_slice() {
        [y] if y.len() == 4 => {
            let y = num(y)? as i32;
            Some((
                NaiveDate::from_ymd_opt(y, 1, 1)?,
                NaiveDate::from_ymd_opt(y, 12, 31)?,
            ))
        }
        [y, m] if y.len() == 4 => {
            let (y, m) = (num(y)? as i32, num(m)?);
            let first = NaiveDate::from_ymd_opt(y, m, 1)?;
            let next = if m == 12 {
                NaiveDate::from_ymd_opt(y + 1, 1, 1)?
            } else {
                NaiveDate::from_ymd_opt(y, m + 1, 1)?
            };
            Some((first, next - Duration::days(1)))
        }
        [y, m, d] if y.len() == 4 => {
            let day = NaiveDate::from_ymd_opt(num(y)? as i32, num(m)?, num(d)?)?;
            Some((day, day))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> DateCtx {
        // 2026-11-17 in UTC+9.
        DateCtx::fixed(NaiveDate::from_ymd_opt(2026, 11, 17).unwrap(), 9 * 3600)
    }

    fn p(s: &str) -> QueryPlan {
        parse_with(s, &ctx())
    }

    #[test]
    fn words_phrases_and_negations() {
        let plan = p(r#"Foo "Two  Words" -bar -"no way" baz"#);
        assert_eq!(plan.words, vec!["foo", "baz"]);
        assert_eq!(plan.phrases, vec!["two  words"]);
        assert_eq!(plan.negs, vec!["bar", "no way"]);
        assert_eq!(plan.longest_term(), Some("two  words"));
    }

    #[test]
    fn lone_dash_and_unterminated_quote() {
        assert_eq!(p("- foo").words, vec!["-", "foo"]);
        assert_eq!(p("\"open ended").phrases, vec!["open ended"]);
    }

    #[test]
    fn ext_kind_hidden() {
        let plan = p("report ext:PDF;.docx kind:dir hidden:yes");
        assert_eq!(plan.words, vec!["report"]);
        assert_eq!(plan.exts, vec!["pdf", "docx"]);
        assert_eq!(plan.kind, Some(KindFilter::Dir));
        assert!(plan.hidden);
    }

    #[test]
    fn malformed_operator_values_become_words() {
        let plan = p("ext: kind:link size:big dm:someday hidden:maybe unknown:x");
        assert!(plan.exts.is_empty() && plan.kind.is_none() && plan.size.is_none());
        assert!(plan.mtime.is_none() && !plan.hidden);
        assert_eq!(
            plan.words,
            vec![
                "ext:",
                "kind:link",
                "size:big",
                "dm:someday",
                "hidden:maybe",
                "unknown:x"
            ]
        );
    }

    #[test]
    fn path_fragments() {
        let plan = p(r"src/Main foo\bar notes");
        assert_eq!(plan.path_frags, vec![r"src\main", r"foo\bar"]);
        assert_eq!(plan.words, vec!["notes"]);
    }

    #[test]
    fn sizes() {
        assert_eq!(
            p("size:>100mb").size,
            Some((Some(100 * 1024 * 1024 + 1), None))
        );
        assert_eq!(p("size:<1kb").size, Some((None, Some(1023))));
        assert_eq!(
            p("size:10mb..1gb").size,
            Some((Some(10 << 20), Some(1 << 30)))
        );
        assert_eq!(p("size:..5kb").size, Some((None, Some(5 << 10))));
        assert_eq!(p("size:512").size, Some((Some(512), Some(512))));
        assert_eq!(p("size:1.5kb").size, Some((Some(1536), Some(1536))));
        assert!(p("size:..").size.is_none());
    }

    #[test]
    fn dates_use_the_local_offset() {
        let day = 86_400;
        let midnight_utc = NaiveDate::from_ymd_opt(2026, 11, 17)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp();
        let start = midnight_utc - 9 * 3600;
        assert_eq!(
            p("dm:today").mtime,
            Some((Some(start), Some(start + day - 1)))
        );
        assert_eq!(
            p("dm:yesterday").mtime,
            Some((Some(start - day), Some(start - 1)))
        );
        assert_eq!(
            p("dm:week").mtime,
            Some((Some(start - 6 * day), Some(start + day - 1)))
        );
        assert_eq!(
            p("dm:month").mtime,
            Some((Some(start - 29 * day), Some(start + day - 1)))
        );
        assert_eq!(
            p("dm:2026-11-17").mtime,
            Some((Some(start), Some(start + day - 1)))
        );
        assert_eq!(p("dm:>2026-11-16").mtime, Some((Some(start), None)));
        assert_eq!(p("dm:<2026-11-17").mtime, Some((None, Some(start - 1))));
    }

    #[test]
    fn year_and_month_spans() {
        let (lo, hi) = p("dm:2026").mtime.unwrap();
        let (jan1, dec31_end) = (lo.unwrap(), hi.unwrap());
        assert_eq!(dec31_end - jan1 + 1, 365 * 86_400);
        let (lo, hi) = p("dm:2026-02").mtime.unwrap();
        assert_eq!(hi.unwrap() - lo.unwrap() + 1, 28 * 86_400);
        let (lo, hi) = p("dm:2026-12").mtime.unwrap();
        assert_eq!(hi.unwrap() - lo.unwrap() + 1, 31 * 86_400);
        assert!(p("dm:2026-13").mtime.is_none());
        assert!(p("dm:2026-02-30").mtime.is_none());
    }

    #[test]
    fn driver_term_choice() {
        assert_eq!(p("ab report x").fts_term(), Some("report"));
        assert_eq!(p("ab x").fts_term(), None);
        assert_eq!(p("ab x").longest_term(), Some("ab"));
        assert!(!p("ext:pdf dm:today").is_name_only());
        assert!(p("ext:pdf").fts_term().is_none());
        assert!(p("   ").is_empty());
    }

    #[test]
    fn unicode_words_fold() {
        assert_eq!(p("ÜBER Cafe\u{301}").words, vec!["uber", "cafe"]);
    }
}
