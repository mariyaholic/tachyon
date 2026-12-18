//! Trigram FTS5 query engine over read-only `sugu.sqlite` (F05, F18, F21, F25).
//!
//! `query_lang::parse` turns the input into a [`QueryPlan`]. One driver fetches candidates and
//! every other predicate runs in Rust on folded strings:
//!
//! - FTS driver: the longest name term with 3 or more characters, through `tachyon_fts MATCH`.
//! - Short driver: the longest term has 1-2 characters. A prefix scan of `tachyon_files` under a
//!   SQLite progress budget; a stopped scan returns what it found with `more = true`.
//! - Filter driver: no name term (`ext:pdf dm:today`). Newest files first through the partial
//!   `mtime` index (directories only with `kind:dir`).
//! - When fewer than five literal matches survive, a scan searches for fuzzy filename and path
//!   matches within the same wall-clock budget.
//!
//! Candidates are capped at `(offset + limit) * 8` (clamped), so paging re-runs the plan with a
//! larger cap.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use rusqlite::types::Value;
use rusqlite::{params_from_iter, Connection, ErrorCode};
use serde::Serialize;

use crate::access::{parent_dir, AccessFilter};
use crate::attrs;
use crate::db::{list_volumes, map_sqlite_err, resolve_frn_path, VolumeRow};
use crate::exit::{Error, Result};
use crate::fold;
use crate::paths::FrnCache;
use crate::programs::{self, ProgramRoot};
use crate::query_lang::{self, DateCtx, KindFilter, QueryPlan};
use crate::rank::{
    cmp_ranked, cmp_recent, is_common_extension, score_name_folded, FuzzyTerm, MatchTier,
    RankSignals, SearchHit,
};

pub const DEFAULT_LIMIT: usize = 50;
pub const SMART_SHORT_CIRCUIT_MIN: usize = 5;
pub const SMART_RESULT_CAP: usize = 8;
/// VM steps between progress-handler calls when the budget counts calls.
const PROGRESS_INTERVAL: i32 = 10_000;
/// VM steps between progress-handler calls when the budget is wall-clock time.
const TIME_PROGRESS_INTERVAL: i32 = 1_000;
/// Default wall-clock budget for the candidate statements of one query. A statement that runs out
/// returns the rows found so far and the response says `more`.
pub const DEFAULT_SCAN_BUDGET: Duration = Duration::from_millis(15);

/// How long candidate statements may run.
#[derive(Debug, Clone, Copy)]
enum Budget {
    /// Until this instant, shared by every statement of the query.
    Until(Instant),
    /// Progress-handler calls per statement (tests).
    Calls(u32),
}

impl Budget {
    fn expired(self) -> bool {
        matches!(self, Self::Until(deadline) if Instant::now() >= deadline)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SortKey {
    /// Ranking order.
    #[default]
    Rank,
    /// Largest first; entries without a size last.
    Size,
    /// Newest first.
    Date,
    /// Folded name, ascending.
    Name,
}

#[derive(Debug, Clone, Default)]
pub struct QueryFilter {
    pub limit: usize,
    pub offset: usize,
    pub kind: Option<String>,
    pub root: Option<String>,
    /// Include hidden and system entries (config `show_hidden`).
    pub show_hidden: bool,
    /// Include rows of offline volumes.
    pub include_offline: bool,
    pub sort: SortKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MatchKind {
    #[default]
    Literal,
    Smart,
}

#[derive(Debug, Clone, Serialize)]
pub struct QueryResultRow {
    pub volume_id: i64,
    pub frn: i64,
    pub name: String,
    pub path: String,
    pub kind: String,
    pub size: Option<i64>,
    pub mtime: Option<i64>,
    pub attrs: i64,
    pub match_kind: MatchKind,
}

#[derive(Debug, Clone, Serialize)]
pub struct QueryResponse {
    pub stale: bool,
    pub results: Vec<QueryResultRow>,
    pub offset: usize,
    /// Candidates exist beyond this page, or the scan stopped early.
    pub more: bool,
    /// Exact when known; `None` means the UI shows "N+".
    pub total_hint: Option<usize>,
    /// Some volume is still filling file sizes.
    pub sizes_partial: bool,
    /// Candidates dropped because the viewing user cannot list their folder.
    pub filtered_by_access: usize,
}

/// Inputs the caller supplies on top of the index. `Default` is "index only".
#[derive(Default)]
pub struct QueryContext<'a> {
    /// Extra candidates not necessarily in the index: programs and ledger entries.
    pub extras: Vec<QueryResultRow>,
    pub program_roots: Vec<ProgramRoot>,
    /// Frecency by `fold::path_key`.
    pub frecency: HashMap<String, f64>,
    /// Path keys pinned for this query.
    pub pins: HashSet<String>,
    pub access: Option<&'a mut dyn AccessFilter>,
    /// Override for `dm:` parsing; `None` uses the machine clock.
    pub date: Option<DateCtx>,
    /// Override of the wall-clock scan budget. `None` uses [`DEFAULT_SCAN_BUDGET`].
    pub scan_budget: Option<Duration>,
    /// Override of the scan budget in progress-handler calls of 10,000 VM steps each. It takes
    /// precedence over `scan_budget` and makes a run repeatable in tests.
    pub scan_budget_calls: Option<u32>,
}

struct Cand {
    hit: SearchHit,
    attrs: i64,
    name_key: String,
    signals: RankSignals,
}

pub fn query_index(
    conn: &Connection,
    raw_query: &str,
    filter: &QueryFilter,
) -> Result<QueryResponse> {
    query_with(conn, raw_query, filter, &mut QueryContext::default())
}

pub fn query_with(
    conn: &Connection,
    raw_query: &str,
    filter: &QueryFilter,
    ctx: &mut QueryContext<'_>,
) -> Result<QueryResponse> {
    let volumes_list = list_volumes(conn)?;
    let (offline_all, sizes_partial) = volume_meta(conn)?;
    let stale = volumes_list
        .iter()
        .any(|v| matches!(v.state.as_str(), "stale" | "error") && !offline_all.contains(&v.id));
    let limit = if filter.limit == 0 {
        DEFAULT_LIMIT
    } else {
        filter.limit
    };
    let offset = filter.offset;
    let want = offset.saturating_add(limit);
    let date = ctx.date.unwrap_or_else(DateCtx::now);
    let plan = query_lang::parse_with(raw_query, &date);
    let mut resp = QueryResponse {
        stale,
        results: Vec::new(),
        offset,
        more: false,
        total_hint: Some(0),
        sizes_partial: false,
        filtered_by_access: 0,
    };
    if plan.is_empty() {
        return Ok(resp);
    }

    resp.sizes_partial = sizes_partial;
    let offline: Vec<i64> = if filter.include_offline {
        Vec::new()
    } else {
        offline_all
    };
    let show_hidden = filter.show_hidden || plan.hidden;
    let cap = want.saturating_mul(8).clamp(200, 4_000) as i64;
    let budget = match ctx.scan_budget_calls {
        Some(n) => Budget::Calls(n),
        None => Budget::Until(Instant::now() + ctx.scan_budget.unwrap_or(DEFAULT_SCAN_BUDGET)),
    };

    let volumes: HashMap<i64, VolumeRow> = volumes_list.into_iter().map(|v| (v.id, v)).collect();

    let fetched = fetch_candidates(conn, &plan, show_hidden, &offline, cap, budget, &volumes)?;
    let capped = fetched.rows.len() as i64 >= cap;
    let mut stopped = fetched.stopped;

    let root_filter = filter
        .root
        .as_deref()
        .map(|r| fold::key(r.trim_end_matches(['\\', '/'])).replace('/', "\\"));
    let kind_filter = filter.kind.as_deref();
    let terms: Vec<&str> = plan.name_terms().collect();
    let boost =
        plan.has_name_terms() && terms.iter().map(|t| t.chars().count()).sum::<usize>() <= 4;

    let mut literal = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for row in fetched.rows {
        let name_key = fold::search_key(&row.name);
        let path_key = fold::key(&row.path);
        if !row_matches(&plan, &row, &name_key, show_hidden)
            || !path_matches(&plan, &path_key)
            || !outer_filters(&row, &path_key, kind_filter, root_filter.as_deref())
        {
            continue;
        }
        let ext = file_extension(&row, &name_key);
        let Some(tier) = all_terms_tier(&row.name, &name_key, terms.iter().copied(), ext) else {
            continue;
        };
        if !seen.insert(path_key.clone()) {
            continue;
        }
        literal.push(make_cand(row, name_key, &path_key, tier, ctx));
    }

    let mut relaxed_extras = Vec::new();
    if plan.has_name_terms() && plan.is_name_only() {
        for row in std::mem::take(&mut ctx.extras) {
            let name_key = fold::search_key(&row.name);
            let path_key = fold::path_key(&row.path);
            if seen.contains(&path_key)
                || !row_matches(&plan, &row, &name_key, show_hidden)
                || !outer_filters(&row, &path_key, kind_filter, root_filter.as_deref())
            {
                continue;
            }
            let ext = file_extension(&row, &name_key);
            if let Some(tier) = all_terms_tier(&row.name, &name_key, terms.iter().copied(), ext) {
                seen.insert(path_key.clone());
                literal.push(make_cand(row, name_key, &path_key, tier, ctx));
            } else if plan.words.len() == 1 && plan.phrases.is_empty() {
                relaxed_extras.push((row, name_key, path_key));
            }
        }
    }
    sort_cands(&mut literal, filter.sort, plan.has_name_terms(), boost);
    let mut access_limited = false;
    if ctx.access.is_some() {
        let mut visible = 0;
        let access_limit = want.saturating_add(1).max(SMART_SHORT_CIRCUIT_MIN);
        literal.retain(|c| {
            if access_limited || !can_list_candidate(c, ctx, &mut resp) {
                return false;
            }
            visible += 1;
            access_limited = visible > access_limit;
            !access_limited
        });
    }

    let mut smart = Vec::new();
    if literal.len() < SMART_SHORT_CIRCUIT_MIN && !plan.words.is_empty() {
        let fuzzy_words: Vec<_> = plan.words.iter().map(|w| FuzzyTerm::new(w)).collect();
        let indexed: HashSet<_> = literal
            .iter()
            .filter(|c| c.hit.volume_id != 0)
            .map(|c| (c.hit.volume_id, c.hit.frn))
            .collect();
        let can_match_path = terms.len() > 1;
        let fts_term = plan.fts_term();
        let ascii_fts_term = fts_term.filter(|t| t.is_ascii());
        let short = terms.len() == 1 && fts_term.is_none();
        let mut added = 0;
        let Where { conds, args } = sql_filters(&plan, show_hidden, &offline);
        let sql = format!(
            "SELECT f.volume_id, f.frn, f.name, NULL, f.kind, f.size, f.mtime, f.attrs
             FROM tachyon_files f{}",
            where_clause(&conds)
        );
        stopped |= visit_rows(conn, &sql, args, true, budget, &volumes, |mut row, path| {
            if indexed.contains(&(row.volume_id, row.frn)) {
                return Ok(false);
            }
            let name_key = fold::search_key(&row.name);
            if !row_matches(&plan, &row, &name_key, show_hidden) {
                return Ok(false);
            }
            let phrases = plan.phrases.iter().map(String::as_str);
            let Some(phrase_tier) = all_terms_tier(&row.name, &name_key, phrases, None) else {
                return Ok(false);
            };
            let ext = file_extension(&row, &name_key);
            let name_tier = relaxed_name_tier(&row.name, &name_key, &fuzzy_words, short, ext);
            if name_tier.is_none() && !can_match_path {
                return Ok(false);
            }
            if name_tier.is_some_and(|tier| tier <= MatchTier::Substring)
                && ascii_fts_term.is_some_and(|t| name_key.contains(t))
            {
                // ASCII literal matches come from the trigram index.
                return Ok(false);
            }
            row.path = path()?;
            let path_key = fold::path_key(&row.path);
            if seen.contains(&path_key)
                || !path_matches(&plan, &path_key)
                || !outer_filters(&row, &path_key, kind_filter, root_filter.as_deref())
            {
                return Ok(false);
            }
            let tier = if let Some(tier) = name_tier {
                tier.max(phrase_tier)
            } else {
                let folded_path = fold::search_key(&row.path);
                if !fuzzy_words.iter().enumerate().all(|(i, word)| {
                    folded_path.contains(word.folded)
                        || relaxed_word_tier(&row.name, &name_key, word, i, ext).is_some()
                }) {
                    return Ok(false);
                }
                MatchTier::Path
            };
            seen.insert(path_key.clone());
            let cand = make_cand(row, name_key, &path_key, tier, ctx);
            if tier <= MatchTier::Substring {
                if can_list_candidate(&cand, ctx, &mut resp) {
                    literal.push(cand);
                }
            } else {
                smart.push(cand);
            }
            added += 1;
            Ok(added >= cap)
        })?;
        sort_cands(&mut literal, filter.sort, true, boost);
        if literal.len() < SMART_SHORT_CIRCUIT_MIN {
            for (row, name_key, path_key) in relaxed_extras {
                if let Some(tier) = fuzzy_words[0].score(&row.name, &name_key) {
                    if seen.insert(path_key.clone()) {
                        smart.push(make_cand(row, name_key, &path_key, tier, ctx));
                    }
                }
            }
        } else {
            smart.clear();
        }
    }

    sort_cands(&mut smart, SortKey::Rank, true, boost);
    let mut smart: Vec<_> = smart
        .into_iter()
        .filter(|c| can_list_candidate(c, ctx, &mut resp))
        .take(SMART_RESULT_CAP)
        .collect();
    if filter.sort != SortKey::Rank {
        sort_cands(&mut smart, filter.sort, true, boost);
    }

    let total = literal.len() + smart.len();
    resp.more = total > want || capped || stopped || access_limited;
    resp.total_hint = if capped || stopped || access_limited {
        None
    } else {
        Some(total)
    };
    resp.results = literal
        .into_iter()
        .map(|c| (c, MatchKind::Literal))
        .chain(smart.into_iter().map(|c| (c, MatchKind::Smart)))
        .skip(offset)
        .take(limit)
        .map(|(c, match_kind)| QueryResultRow {
            volume_id: c.hit.volume_id,
            frn: c.hit.frn,
            name: c.hit.name,
            path: c.hit.path,
            kind: c.hit.kind,
            size: c.hit.size,
            mtime: c.hit.mtime,
            attrs: c.attrs,
            match_kind,
        })
        .collect();
    Ok(resp)
}

fn can_list_candidate(cand: &Cand, ctx: &mut QueryContext<'_>, resp: &mut QueryResponse) -> bool {
    let allowed = ctx
        .access
        .as_deref_mut()
        .is_none_or(|access| access.can_list(Path::new(parent_dir(&cand.hit.path))));
    resp.filtered_by_access += usize::from(!allowed);
    allowed
}

fn make_cand(
    row: QueryResultRow,
    name_key: String,
    path_key: &str,
    tier: MatchTier,
    ctx: &QueryContext<'_>,
) -> Cand {
    let signals = RankSignals {
        pinned: ctx.pins.contains(path_key),
        program: programs::is_program(path_key, &ctx.program_roots),
        frecency: ctx.frecency.get(path_key).copied().unwrap_or(0.0),
    };
    Cand {
        attrs: row.attrs,
        hit: SearchHit {
            volume_id: row.volume_id,
            frn: row.frn,
            name: row.name,
            path: row.path,
            kind: row.kind,
            size: row.size,
            mtime: row.mtime,
            tier,
        },
        name_key,
        signals,
    }
}

fn sort_cands(cands: &mut [Cand], sort: SortKey, has_terms: bool, boost: bool) {
    let rank = |a: &Cand, b: &Cand| {
        if has_terms {
            cmp_ranked((&a.hit, &a.signals), (&b.hit, &b.signals), boost)
        } else {
            cmp_recent((&a.hit, &a.signals), (&b.hit, &b.signals))
        }
    };
    match sort {
        SortKey::Rank => cands.sort_by(rank),
        SortKey::Size => cands.sort_by(|a, b| {
            b.hit
                .size
                .unwrap_or(-1)
                .cmp(&a.hit.size.unwrap_or(-1))
                .then_with(|| rank(a, b))
        }),
        SortKey::Date => cands.sort_by(|a, b| {
            b.hit
                .mtime
                .unwrap_or(i64::MIN)
                .cmp(&a.hit.mtime.unwrap_or(i64::MIN))
                .then_with(|| rank(a, b))
        }),
        SortKey::Name => cands.sort_by(|a, b| a.name_key.cmp(&b.name_key).then_with(|| rank(a, b))),
    }
}

fn all_terms_tier<'a>(
    name: &str,
    name_key: &str,
    terms: impl Iterator<Item = &'a str>,
    ext: Option<&str>,
) -> Option<MatchTier> {
    terms
        .enumerate()
        .try_fold(MatchTier::Exact, |worst, (i, term)| {
            let tier =
                extension_tier(term, i, ext).or_else(|| score_name_folded(name, name_key, term))?;
            Some(worst.max(tier))
        })
}

fn file_extension<'a>(row: &QueryResultRow, name_key: &'a str) -> Option<&'a str> {
    if row.kind == "dir" {
        return None;
    }
    name_key
        .rsplit_once('.')
        .filter(|(stem, _)| !stem.is_empty())
        .map(|(_, ext)| ext)
}

fn extension_tier(term: &str, position: usize, ext: Option<&str>) -> Option<MatchTier> {
    (position > 0 && ext == Some(term) && is_common_extension(term)).then_some(MatchTier::Exact)
}

fn relaxed_name_tier(
    name: &str,
    name_key: &str,
    words: &[FuzzyTerm<'_>],
    short: bool,
    ext: Option<&str>,
) -> Option<MatchTier> {
    words
        .iter()
        .enumerate()
        .try_fold(MatchTier::Exact, |worst, (i, word)| {
            let tier = relaxed_word_tier(name, name_key, word, i, ext)?;
            // A short name term can match a prefix, a word start or initials.
            if short && tier > MatchTier::WordStart && tier != MatchTier::Acronym {
                return None;
            }
            Some(worst.max(tier))
        })
}

fn relaxed_word_tier(
    name: &str,
    name_key: &str,
    word: &FuzzyTerm<'_>,
    position: usize,
    ext: Option<&str>,
) -> Option<MatchTier> {
    if let Some(tier) = extension_tier(word.folded, position, ext) {
        return Some(tier);
    }
    // A separator followed by digits identifies a literal number or version in a filename.
    if word
        .folded
        .split(['_', '-', '.'])
        .skip(1)
        .any(|part| part.starts_with(|c: char| c.is_ascii_digit()))
    {
        return score_name_folded(name, name_key, word.folded);
    }
    word.score(name, name_key)
}

fn outer_filters(
    row: &QueryResultRow,
    path_key: &str,
    kind: Option<&str>,
    root: Option<&str>,
) -> bool {
    if let Some(k) = kind {
        if !row.kind.eq_ignore_ascii_case(k) {
            return false;
        }
    }
    if let Some(r) = root {
        if path_key.len() < r.len() {
            return false;
        }
        let prefix_eq = path_key
            .bytes()
            .take(r.len())
            .zip(r.bytes())
            .all(|(a, b)| a == b || ((a == b'/' || a == b'\\') && (b == b'/' || b == b'\\')));
        if !prefix_eq {
            return false;
        }
        if path_key.len() > r.len() {
            let next = path_key.as_bytes()[r.len()];
            if next != b'\\' && next != b'/' {
                return false;
            }
        }
    }
    true
}

fn row_matches(plan: &QueryPlan, row: &QueryResultRow, name_key: &str, show_hidden: bool) -> bool {
    if !show_hidden && attrs::is_hidden_or_system(row.attrs) {
        return false;
    }
    if plan.negs.iter().any(|n| name_key.contains(n.as_str())) {
        return false;
    }
    match plan.kind {
        Some(KindFilter::Dir) if row.kind != "dir" => return false,
        Some(KindFilter::File) if row.kind == "dir" => return false,
        _ => {}
    }
    if !plan.exts.is_empty() {
        if row.kind == "dir" {
            return false;
        }
        let ext = name_key.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
        if !plan.exts.iter().any(|e| e == ext) {
            return false;
        }
    }
    if let Some((lo, hi)) = plan.size {
        match row.size {
            Some(s) if lo.is_none_or(|l| s >= l) && hi.is_none_or(|h| s <= h) => {}
            _ => return false,
        }
    }
    if let Some((lo, hi)) = plan.mtime {
        match row.mtime {
            Some(m) if lo.is_none_or(|l| m >= l) && hi.is_none_or(|h| m <= h) => {}
            _ => return false,
        }
    }
    true
}

fn path_matches(plan: &QueryPlan, path_key: &str) -> bool {
    if plan.path_frags.is_empty() {
        return true;
    }
    let p = fold::search_key(path_key).replace('/', "\\");
    plan.path_frags.iter().all(|f| p.contains(f.as_str()))
}

/// Offline volume ids and whether any volume has a partial size fill.
fn volume_meta(conn: &Connection) -> Result<(Vec<i64>, bool)> {
    let mut stmt = conn
        .prepare_cached("SELECT key, value FROM tachyon_meta WHERE key LIKE 'volume.%'")
        .map_err(map_sqlite_err)?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(map_sqlite_err)?;
    let mut offline = Vec::new();
    let mut partial = false;
    for row in rows {
        let (key, value) = row.map_err(map_sqlite_err)?;
        let mut parts = key.split('.');
        let (_, id, what) = (parts.next(), parts.next(), parts.next());
        match (id.and_then(|i| i.parse::<i64>().ok()), what) {
            (Some(id), Some("offline")) if value == "1" => offline.push(id),
            (Some(_), Some("sizes")) if value == "partial" => partial = true,
            _ => {}
        }
    }
    Ok((offline, partial))
}

struct Fetched {
    rows: Vec<QueryResultRow>,
    stopped: bool,
}

struct Where {
    conds: Vec<String>,
    args: Vec<Value>,
}

/// SQL-side predicates. They run before the candidate cap, so capped queries do not lose rows to
/// predicates applied later in Rust. Rust re-checks every one of them.
fn sql_filters(plan: &QueryPlan, show_hidden: bool, offline: &[i64]) -> Where {
    let mut w = Where {
        conds: Vec::new(),
        args: Vec::new(),
    };
    match plan.kind {
        Some(KindFilter::Dir) => w.conds.push("f.kind = 'dir'".into()),
        Some(KindFilter::File) => w.conds.push("f.kind <> 'dir'".into()),
        None => {}
    }
    if let Some((lo, hi)) = plan.size {
        if let Some(lo) = lo {
            w.conds.push("f.size >= ?".into());
            w.args.push(Value::Integer(lo));
        }
        if let Some(hi) = hi {
            w.conds.push("f.size <= ?".into());
            w.args.push(Value::Integer(hi));
        }
        w.conds.push("f.size IS NOT NULL".into());
    }
    if let Some((lo, hi)) = plan.mtime {
        if let Some(lo) = lo {
            w.conds.push("f.mtime >= ?".into());
            w.args.push(Value::Integer(lo));
        }
        if let Some(hi) = hi {
            w.conds.push("f.mtime <= ?".into());
            w.args.push(Value::Integer(hi));
        }
        w.conds.push("f.mtime IS NOT NULL".into());
    }
    if !show_hidden {
        w.conds
            .push(format!("(f.attrs & {}) = 0", attrs::HIDDEN | attrs::SYSTEM));
    }
    if !plan.exts.is_empty() {
        let likes = plan
            .exts
            .iter()
            .map(|_| "tachyon_match(f.name) LIKE ? ESCAPE '\\'")
            .collect::<Vec<_>>()
            .join(" OR ");
        w.conds.push(format!("f.kind <> 'dir' AND ({likes})"));
        for e in &plan.exts {
            w.args.push(Value::Text(format!("%.{}", like_escape(e))));
        }
    }
    if !offline.is_empty() {
        let ids = offline
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        w.conds.push(format!("f.volume_id NOT IN ({ids})"));
    }
    w
}

fn like_escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn where_clause(conds: &[String]) -> String {
    if conds.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", conds.join(" AND "))
    }
}

fn fetch_candidates(
    conn: &Connection,
    plan: &QueryPlan,
    show_hidden: bool,
    offline: &[i64],
    cap: i64,
    budget: Budget,
    volumes: &HashMap<i64, VolumeRow>,
) -> Result<Fetched> {
    let w = sql_filters(plan, show_hidden, offline);
    if let Some(term) = plan.fts_term() {
        let escaped = term.replace('"', "\"\"");
        let mut args = vec![Value::Text(format!("\"{escaped}\""))];
        args.extend(w.args.iter().cloned());
        args.push(Value::Integer(cap));
        let extra = if w.conds.is_empty() {
            String::new()
        } else {
            format!(" AND {}", w.conds.join(" AND "))
        };
        let sql = format!(
            "SELECT f.volume_id, f.frn, f.name, fts.path, f.kind, f.size, f.mtime, f.attrs
             FROM tachyon_fts fts
             JOIN tachyon_files f ON f.volume_id = fts.volume_id AND f.frn = fts.frn
             WHERE tachyon_fts MATCH ?{extra} LIMIT ?"
        );
        let mut got = run_rows(conn, &sql, args, false, budget, volumes)?;
        if got.rows.len() as i64 >= cap && !got.stopped {
            // The cap cut the match list in storage order, so the exact or prefix match of a
            // common word can lie beyond it. FTS5 `^"term"` restricts the scan to rows whose
            // first trigram starts at offset 0 (prefix matches only), avoiding scanning mid-name
            // matches before sorting shortest names first.
            let n = term.chars().count() as i64;
            let mut args = vec![
                Value::Text(format!("^\"{escaped}\"")),
                Value::Integer(n),
                Value::Text(term.to_string()),
            ];
            args.extend(w.args.iter().cloned());
            args.push(Value::Integer(cap));
            let sql = format!(
                "SELECT f.volume_id, f.frn, f.name, fts.path, f.kind, f.size, f.mtime, f.attrs
                 FROM tachyon_fts fts
                 JOIN tachyon_files f ON f.volume_id = fts.volume_id AND f.frn = fts.frn
                 WHERE tachyon_fts MATCH ? AND substr(tachyon_match(f.name), 1, ?) = ?{extra}
                 ORDER BY length(f.name) LIMIT ?"
            );
            let first = run_rows(conn, &sql, args, false, budget, volumes)?;
            let seen: HashSet<(i64, i64)> =
                first.rows.iter().map(|r| (r.volume_id, r.frn)).collect();
            got.rows.retain(|r| !seen.contains(&(r.volume_id, r.frn)));
            got.stopped |= first.stopped;
            let mut rows = first.rows;
            rows.append(&mut got.rows);
            got.rows = rows;
        }
        if !got.rows.is_empty() || term.is_ascii() {
            return Ok(got);
        }
        // Outside ASCII, the tokenizer and `tachyon_match` can fold the same term differently.
        // Check for a literal match before trying the relaxed scan.
        let mut args = vec![Value::Text(term.to_string())];
        args.extend(w.args.iter().cloned());
        args.push(Value::Integer(cap));
        let extra = if w.conds.is_empty() {
            String::new()
        } else {
            format!(" AND {}", w.conds.join(" AND "))
        };
        let sql = format!(
            "SELECT f.volume_id, f.frn, f.name, NULL, f.kind, f.size, f.mtime, f.attrs
             FROM tachyon_files f
             WHERE instr(tachyon_match(f.name), ?) > 0{extra} LIMIT ?"
        );
        return run_rows(conn, &sql, args, true, budget, volumes);
    }

    let mut conds = w.conds.clone();
    let mut args: Vec<Value> = Vec::new();
    let mut order = "";
    if let Some(term) = plan.longest_term() {
        let n = term.chars().count() as i64;
        conds.insert(0, "substr(tachyon_match(f.name), 1, ?) = ?".into());
        args.push(Value::Integer(n));
        args.push(Value::Text(term.to_string()));
    } else {
        if plan.kind != Some(KindFilter::Dir) {
            conds.push("f.kind = 'file'".into());
        }
        order = " ORDER BY f.mtime DESC";
    }
    args.extend(w.args.iter().cloned());
    args.push(Value::Integer(cap));
    let sql = format!(
        "SELECT f.volume_id, f.frn, f.name, NULL, f.kind, f.size, f.mtime, f.attrs
         FROM tachyon_files f{}{order} LIMIT ?",
        where_clause(&conds)
    );
    run_rows(conn, &sql, args, true, budget, volumes)
}

fn run_rows(
    conn: &Connection,
    sql: &str,
    args: Vec<Value>,
    resolve_path: bool,
    budget: Budget,
    volumes: &HashMap<i64, VolumeRow>,
) -> Result<Fetched> {
    let mut rows = Vec::new();
    let stopped = visit_rows(
        conn,
        sql,
        args,
        resolve_path,
        budget,
        volumes,
        |mut row, path| {
            row.path = path()?;
            rows.push(row);
            Ok(false)
        },
    )?;
    Ok(Fetched { rows, stopped })
}

/// Visits rows under the progress budget. The visitor resolves paths only when it needs them.
fn visit_rows(
    conn: &Connection,
    sql: &str,
    args: Vec<Value>,
    resolve_path: bool,
    budget: Budget,
    volumes: &HashMap<i64, VolumeRow>,
    mut visit: impl FnMut(QueryResultRow, &mut dyn FnMut() -> Result<String>) -> Result<bool>,
) -> Result<bool> {
    match budget {
        Budget::Calls(limit) => {
            let mut calls = 0u32;
            conn.progress_handler(
                PROGRESS_INTERVAL,
                Some(move || {
                    calls += 1;
                    calls > limit
                }),
            );
        }
        Budget::Until(deadline) => {
            conn.progress_handler(
                TIME_PROGRESS_INTERVAL,
                Some(move || Instant::now() >= deadline),
            );
        }
    }
    let out = (|| {
        let mut stmt = conn.prepare_cached(sql).map_err(map_sqlite_err)?;
        let mut rows = stmt
            .query(params_from_iter(args.iter()))
            .map_err(map_sqlite_err)?;
        let mut cache = FrnCache::default();
        let mut step = 0u32;
        loop {
            if step & 63 == 0 && budget.expired() {
                return Ok(true);
            }
            step = step.wrapping_add(1);
            let Some(row) = rows.next().map_err(map_sqlite_err)? else {
                return Ok(false);
            };
            let item = (|| -> rusqlite::Result<QueryResultRow> {
                Ok(QueryResultRow {
                    volume_id: row.get(0)?,
                    frn: row.get(1)?,
                    name: row.get(2)?,
                    path: String::new(),
                    kind: row.get(4)?,
                    size: row.get(5)?,
                    mtime: row.get(6)?,
                    attrs: row.get(7)?,
                    match_kind: MatchKind::Literal,
                })
            })()
            .map_err(map_sqlite_err)?;
            let (volume_id, frn) = (item.volume_id, item.frn);
            let volume = volumes.get(&volume_id);
            if resolve_path && volume.is_none() {
                continue;
            }
            let mut path = || {
                if let Some(vol) = volume.filter(|_| resolve_path) {
                    return resolve_frn_path(
                        conn,
                        &mut cache,
                        volume_id,
                        frn,
                        &vol.mount,
                        vol.root_frn,
                    );
                }
                row.get(3).map_err(map_sqlite_err)
            };
            if visit(item, &mut path)? {
                return Ok(true);
            }
        }
    })();
    conn.progress_handler(0, None::<fn() -> bool>);
    match out {
        Err(Error::Db(rusqlite::Error::SqliteFailure(e, _)))
            if e.code == ErrorCode::OperationInterrupted =>
        {
            Ok(true)
        }
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{open_readonly, open_writer, upsert_volume};
    use rusqlite::params;

    fn db(label: &str) -> (std::path::PathBuf, Connection) {
        let dir = std::env::temp_dir().join(format!("tachyon-q-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let conn = open_writer(&dir.join("sugu.sqlite"), 2000).unwrap();
        (dir, conn)
    }

    struct Seed<'a> {
        name: &'a str,
        parent: i64,
        kind: &'a str,
        size: Option<i64>,
        mtime: Option<i64>,
        attrs: i64,
    }

    fn put(conn: &Connection, vol: i64, frn: i64, s: &Seed<'_>, path: &str) {
        conn.execute(
            "INSERT INTO tachyon_files VALUES (?1,?2,?3,?4,1,?5,?6,?7,?8)",
            params![vol, frn, s.parent, s.name, s.kind, s.size, s.mtime, s.attrs],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO tachyon_fts (name, path, volume_id, frn) VALUES (?1,?2,?3,?4)",
            params![crate::fold::fts_name(s.name), path, vol, frn],
        )
        .unwrap();
    }

    fn file(name: &str) -> Seed<'_> {
        Seed {
            name,
            parent: 6,
            kind: "file",
            size: Some(10),
            mtime: Some(1_000),
            attrs: 0,
        }
    }

    fn names(resp: &QueryResponse) -> Vec<&str> {
        resp.results.iter().map(|r| r.name.as_str()).collect()
    }

    fn fixture(label: &str) -> (std::path::PathBuf, Connection) {
        let (dir, conn) = db(label);
        let vol = upsert_volume(&conn, r"C:\", Some(1), "usn", Some(1), Some(5), "idle").unwrap();
        put(
            &conn,
            vol,
            6,
            &Seed {
                parent: 5,
                kind: "dir",
                size: None,
                ..file("docs")
            },
            r"C:\docs",
        );
        let rows: Vec<(i64, Seed<'_>)> = vec![
            (
                10,
                Seed {
                    size: Some(2 << 20),
                    mtime: Some(2_000),
                    ..file("report_final.pdf")
                },
            ),
            (
                11,
                Seed {
                    size: Some(10),
                    mtime: Some(3_000),
                    ..file("report_draft.docx")
                },
            ),
            (
                12,
                Seed {
                    attrs: 2,
                    ..file("report_hidden.pdf")
                },
            ),
            (
                13,
                Seed {
                    parent: 5,
                    kind: "dir",
                    size: None,
                    ..file("reports")
                },
            ),
            (
                14,
                Seed {
                    size: Some(5 << 30),
                    mtime: Some(4_000),
                    ..file("backup.iso")
                },
            ),
            (
                15,
                Seed {
                    size: None,
                    mtime: Some(5_000),
                    ..file("alpha.txt")
                },
            ),
            (
                16,
                Seed {
                    mtime: Some(6_000),
                    ..file("ab.txt")
                },
            ),
            (
                17,
                Seed {
                    mtime: Some(7_000),
                    ..file("zab.txt")
                },
            ),
        ];
        for (frn, s) in &rows {
            let path = if s.name == "reports" {
                format!(r"C:\{}", s.name)
            } else {
                format!(r"C:\docs\{}", s.name)
            };
            put(&conn, vol, *frn, s, &path);
        }
        (dir, conn)
    }

    fn ro(dir: &std::path::Path) -> Connection {
        open_readonly(&dir.join("sugu.sqlite"), 2000).unwrap()
    }

    fn ctx_fixed<'a>() -> QueryContext<'a> {
        QueryContext {
            date: Some(DateCtx::fixed(
                chrono::NaiveDate::from_ymd_opt(1970, 1, 1).unwrap(),
                0,
            )),
            ..Default::default()
        }
    }

    #[test]
    fn words_must_all_match_and_negation_excludes() {
        let (dir, _w) = fixture("words");
        let c = ro(&dir);
        let f = QueryFilter::default();
        let r = query_index(&c, "report final", &f).unwrap();
        assert_eq!(names(&r), vec!["report_final.pdf"]);
        let r = query_index(&c, "report -draft ext:pdf", &f).unwrap();
        assert_eq!(names(&r), vec!["report_final.pdf"]);
        assert_eq!(r.total_hint, Some(1));
        assert!(!r.more);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn relaxed_scan_finds_typos_abbreviations_and_separator_spanning_terms() {
        let (dir, conn) = db("vague");
        let vol = upsert_volume(&conn, r"C:\", Some(1), "usn", Some(1), Some(5), "idle").unwrap();
        for (i, name) in [
            "tachyon.exe",
            "tacyon.txt",
            "resume.pdf",
            "package.json",
            "README.md",
            "my_budget_2025.xlsx",
        ]
        .into_iter()
        .enumerate()
        {
            put(
                &conn,
                vol,
                10 + i as i64,
                &file(name),
                &format!(r"C:\{name}"),
            );
        }
        let c = ro(&dir);
        let filter = QueryFilter::default();
        let ranked = query_index(&c, "tacyon", &filter).unwrap();
        assert_eq!(names(&ranked), ["tacyon.txt", "tachyon.exe"]);
        for (query, expected) in [
            ("resuem", "resume.pdf"),
            ("pkgjs", "package.json"),
            ("pj", "package.json"),
            ("bu", "my_budget_2025.xlsx"),
            ("rmd", "README.md"),
            ("my bud", "my_budget_2025.xlsx"),
            ("my budget", "my_budget_2025.xlsx"),
            ("budget2025", "my_budget_2025.xlsx"),
        ] {
            let r = query_index(&c, query, &filter).unwrap();
            assert!(names(&r).contains(&expected), "{query}: {:?}", names(&r));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn five_literal_matches_skip_the_relaxed_scan() {
        let (dir, conn) = db("smart-short-circuit");
        let vol = upsert_volume(&conn, r"C:\", Some(1), "usn", Some(1), Some(5), "idle").unwrap();
        conn.execute_batch("BEGIN").unwrap();
        for i in 0..2_000 {
            put(
                &conn,
                vol,
                10 + i,
                &file(&format!("tachyon.{i:04}")),
                &format!(r"C:\tachyon.{i:04}"),
            );
        }
        for i in 0..SMART_SHORT_CIRCUIT_MIN as i64 {
            put(
                &conn,
                vol,
                3_000 + i,
                &file(&format!("tacyon_{i}.txt")),
                &format!(r"C:\tacyon_{i}.txt"),
            );
        }
        conn.execute_batch("COMMIT").unwrap();
        let c = ro(&dir);
        let mut ctx = QueryContext {
            scan_budget_calls: Some(0),
            ..Default::default()
        };
        let r = query_with(&c, "tacyon", &QueryFilter::default(), &mut ctx).unwrap();
        assert_eq!(r.results.len(), SMART_SHORT_CIRCUIT_MIN);
        assert!(r
            .results
            .iter()
            .all(|row| row.match_kind == MatchKind::Literal));
        assert_eq!(r.total_hint, Some(SMART_SHORT_CIRCUIT_MIN));
        assert!(!r.more);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sparse_literals_are_followed_by_the_eight_best_smart_matches() {
        let (dir, conn) = db("smart-cap");
        let vol = upsert_volume(&conn, r"C:\", Some(1), "usn", Some(1), Some(5), "idle").unwrap();
        for i in 0..12 {
            let name = format!("tachyon.{i:02}");
            put(
                &conn,
                vol,
                10 + i,
                &Seed {
                    parent: 5,
                    mtime: Some(i),
                    ..file(&name)
                },
                &format!(r"C:\{name}"),
            );
        }
        for i in 0..4 {
            let name = format!("tacyon_{i}.txt");
            put(&conn, vol, 30 + i, &file(&name), &format!(r"C:\{name}"));
        }
        let c = ro(&dir);
        let mut ctx = QueryContext {
            scan_budget_calls: Some(1),
            pins: HashSet::from([r"c:\tachyon.00".to_owned()]),
            ..Default::default()
        };
        let r = query_with(&c, "tacyon", &QueryFilter::default(), &mut ctx).unwrap();
        let (literal, smart) = r.results.split_at(4);
        assert!(literal
            .iter()
            .all(|row| row.match_kind == MatchKind::Literal));
        assert_eq!(smart.len(), SMART_RESULT_CAP);
        assert!(smart.iter().all(|row| row.match_kind == MatchKind::Smart));
        assert_eq!(
            smart.iter().map(|row| row.frn).collect::<Vec<_>>(),
            [10, 21, 20, 19, 18, 17, 16, 15]
        );
        assert_eq!(r.total_hint, Some(4 + SMART_RESULT_CAP));
        assert!(!r.more);
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["results"][0]["match_kind"], "literal");
        assert_eq!(json["results"][4]["match_kind"], "smart");
        let page = QueryFilter {
            offset: 4,
            limit: 3,
            ..Default::default()
        };
        let r = query_with(&c, "tacyon", &page, &mut ctx).unwrap();
        assert_eq!(names(&r), ["tachyon.00", "tachyon.11", "tachyon.10"]);
        assert_eq!(r.total_hint, Some(4 + SMART_RESULT_CAP));
        assert!(r.more);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn matching_extensions_rank_as_strong_literal_terms() {
        let (dir, conn) = db("extension-intent");
        let vol = upsert_volume(&conn, r"C:\", Some(1), "usn", Some(1), Some(5), "idle").unwrap();
        for (i, name) in ["report_pdf.txt", "report 2026.pdf", "report.pdf"]
            .into_iter()
            .enumerate()
        {
            put(
                &conn,
                vol,
                10 + i as i64,
                &file(name),
                &format!(r"C:\{name}"),
            );
        }
        put(
            &conn,
            vol,
            20,
            &Seed {
                parent: 5,
                kind: "dir",
                ..file("pdf")
            },
            r"C:\pdf",
        );
        put(
            &conn,
            vol,
            21,
            &Seed {
                parent: 20,
                ..file("report.docx")
            },
            r"C:\pdf\report.docx",
        );
        let c = ro(&dir);
        let r = query_index(&c, "report PDF", &QueryFilter::default()).unwrap();
        assert_eq!(
            names(&r),
            [
                "report.pdf",
                "report 2026.pdf",
                "report_pdf.txt",
                "report.docx"
            ]
        );
        assert!(r.results[..3]
            .iter()
            .all(|row| row.match_kind == MatchKind::Literal));
        assert_eq!(r.results[3].match_kind, MatchKind::Smart);
        let r = query_index(&c, "pdf report", &QueryFilter::default()).unwrap();
        assert_eq!(
            names(&r),
            [
                "report.pdf",
                "report_pdf.txt",
                "report 2026.pdf",
                "report.docx"
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_words_fill_the_page_after_filename_matches() {
        let (dir, conn) = db("path_words");
        let vol = upsert_volume(&conn, r"C:\", Some(1), "usn", Some(1), Some(5), "idle").unwrap();
        for (frn, parent, name, path) in [
            (6, 5, "Users", r"C:\Users"),
            (7, 6, "me", r"C:\Users\me"),
            (8, 7, "Downloads", r"C:\Users\me\Downloads"),
        ] {
            put(
                &conn,
                vol,
                frn,
                &Seed {
                    parent,
                    kind: "dir",
                    size: None,
                    ..file(name)
                },
                path,
            );
        }
        let path = r"C:\Users\me\Downloads\resume.pdf";
        put(
            &conn,
            vol,
            10,
            &Seed {
                parent: 8,
                ..file("resume.pdf")
            },
            path,
        );
        put(
            &conn,
            vol,
            11,
            &file("downloads_resume.pdf"),
            r"C:\Users\downloads_resume.pdf",
        );

        let c = ro(&dir);
        let r = query_index(&c, "downloads resume ext:pdf", &QueryFilter::default()).unwrap();
        assert_eq!(names(&r), ["downloads_resume.pdf", "resume.pdf"]);
        assert_eq!(r.results[1].path, path);

        let one = QueryFilter {
            limit: 1,
            ..Default::default()
        };
        let r = query_index(&c, "downloads resume", &one).unwrap();
        assert_eq!(names(&r), ["downloads_resume.pdf"]);
        assert_eq!(r.total_hint, Some(2));
        assert!(r.more);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn phrase_and_path_fragment() {
        let (dir, _w) = fixture("phrase");
        let c = ro(&dir);
        let f = QueryFilter::default();
        let r = query_index(&c, "\"report_draft\"", &f).unwrap();
        assert_eq!(names(&r), vec!["report_draft.docx"]);
        let r = query_index(&c, r"docs\report_f", &f).unwrap();
        assert_eq!(names(&r), vec!["report_final.pdf"]);
        let r = query_index(&c, r"nowhere\report", &f).unwrap();
        assert!(r.results.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hidden_rows_need_show_hidden_or_operator() {
        let (dir, _w) = fixture("hidden");
        let c = ro(&dir);
        let r = query_index(&c, "report_hidden", &QueryFilter::default()).unwrap();
        assert!(r.results.is_empty());
        let r = query_index(&c, "report_hidden hidden:yes", &QueryFilter::default()).unwrap();
        assert_eq!(r.results.len(), 1);
        let f = QueryFilter {
            show_hidden: true,
            ..Default::default()
        };
        assert_eq!(
            query_index(&c, "report_hidden", &f).unwrap().results.len(),
            1
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn size_filter_skips_null_sizes_and_sorts() {
        let (dir, _w) = fixture("size");
        let c = ro(&dir);
        let f = QueryFilter::default();
        let r = query_index(&c, "size:>1mb", &f).unwrap();
        let mut n = names(&r);
        n.sort();
        assert_eq!(n, vec!["backup.iso", "report_final.pdf"]);
        let r = query_index(&c, "size:>1kb alpha", &f).unwrap();
        assert!(
            r.results.is_empty(),
            "NULL size never matches a size filter"
        );
        let r = query_index(
            &c,
            "size:>1mb",
            &QueryFilter {
                sort: SortKey::Size,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(names(&r), vec!["backup.iso", "report_final.pdf"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn filter_driver_orders_newest_first_and_dates_filter() {
        let (dir, _w) = fixture("recent");
        let c = ro(&dir);
        let mut ctx = ctx_fixed();
        let r = query_with(&c, "ext:txt", &QueryFilter::default(), &mut ctx).unwrap();
        assert_eq!(names(&r), vec!["zab.txt", "ab.txt", "alpha.txt"]);
        let r = query_with(
            &c,
            "ext:txt dm:1970-01-01",
            &QueryFilter::default(),
            &mut ctx,
        )
        .unwrap();
        assert_eq!(names(&r).len(), 3, "all fixture mtimes are on 1970-01-01");
        let r = query_with(&c, "ext:txt dm:2026", &QueryFilter::default(), &mut ctx).unwrap();
        assert!(r.results.is_empty());
        let r = query_with(&c, "kind:dir", &QueryFilter::default(), &mut ctx).unwrap();
        let mut n = names(&r);
        n.sort();
        assert_eq!(n, vec!["docs", "reports"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn short_queries_match_prefixes_with_resolved_paths() {
        let (dir, _w) = fixture("short");
        let c = ro(&dir);
        let r = query_index(&c, "ab", &QueryFilter::default()).unwrap();
        assert_eq!(
            names(&r),
            vec!["ab.txt"],
            "prefix only, zab.txt is not a match"
        );
        assert_eq!(r.results[0].path, r"C:\docs\ab.txt");
        let r = query_index(&c, "a", &QueryFilter::default()).unwrap();
        let mut n = names(&r);
        n.sort();
        assert_eq!(n, vec!["ab.txt", "alpha.txt"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stopped_scan_reports_more() {
        let (dir, conn) = db("budget");
        let vol = upsert_volume(&conn, r"C:\", Some(1), "usn", Some(1), Some(5), "idle").unwrap();
        conn.execute_batch("BEGIN").unwrap();
        for i in 0..6_000 {
            put(
                &conn,
                vol,
                100 + i,
                &file(&format!("x{i}.txt")),
                &format!(r"C:\x{i}.txt"),
            );
        }
        conn.execute_batch("COMMIT").unwrap();
        let c = ro(&dir);
        let mut ctx = QueryContext {
            scan_budget_calls: Some(1),
            ..Default::default()
        };
        let r = query_with(&c, "zz", &QueryFilter::default(), &mut ctx).unwrap();
        assert!(r.more, "an interrupted scan must say there may be more");
        assert!(r.total_hint.is_none());
        let r = query_with(&c, "zzzz", &QueryFilter::default(), &mut ctx).unwrap();
        assert!(r.more, "the relaxed scan also has a budget");
        assert!(r.total_hint.is_none());
        let mut ctx = QueryContext::default();
        let r = query_with(&c, "x59", &QueryFilter::default(), &mut ctx).unwrap();
        assert!(!r.results.is_empty());
        // A wall-clock budget that is already spent stops the scan at its first check.
        let mut ctx = QueryContext {
            scan_budget: Some(Duration::ZERO),
            ..Default::default()
        };
        let r = query_with(&c, "zz", &QueryFilter::default(), &mut ctx).unwrap();
        assert!(r.more, "a spent time budget reports more");
        assert!(r.total_hint.is_none());
        // A generous one lets the same scan finish.
        let mut ctx = QueryContext {
            scan_budget: Some(Duration::from_secs(30)),
            ..Default::default()
        };
        let wide = QueryFilter {
            limit: 2000,
            ..Default::default()
        };
        let r = query_with(&c, "x5", &wide, &mut ctx).unwrap();
        assert!(!r.more);
        assert_eq!(r.total_hint, Some(1111));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn paging_reruns_with_larger_cap() {
        let (dir, conn) = db("paging");
        let vol = upsert_volume(&conn, r"C:\", Some(1), "usn", Some(1), Some(5), "idle").unwrap();
        conn.execute_batch("BEGIN").unwrap();
        for i in 0..30 {
            put(
                &conn,
                vol,
                100 + i,
                &file(&format!("item_{i:02}.txt")),
                &format!(r"C:\item_{i:02}.txt"),
            );
        }
        conn.execute_batch("COMMIT").unwrap();
        let c = ro(&dir);
        let f1 = QueryFilter {
            limit: 10,
            ..Default::default()
        };
        let p1 = query_index(&c, "item_", &f1).unwrap();
        assert_eq!(p1.results.len(), 10);
        assert!(p1.more);
        let f2 = QueryFilter {
            limit: 10,
            offset: 20,
            ..Default::default()
        };
        let p3 = query_index(&c, "item_", &f2).unwrap();
        assert_eq!(p3.results.len(), 10);
        assert!(!p3.more);
        assert_eq!(p3.total_hint, Some(30));
        let all: HashSet<_> = p1
            .results
            .iter()
            .chain(&p3.results)
            .map(|r| r.frn)
            .collect();
        assert_eq!(all.len(), 20);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn offline_volumes_are_dropped_unless_requested() {
        let (dir, conn) = fixture("offline");
        let vol2 = upsert_volume(&conn, r"E:\", Some(2), "walk", None, Some(1), "stale").unwrap();
        put(
            &conn,
            vol2,
            900,
            &file("report_usb.pdf"),
            r"E:\report_usb.pdf",
        );
        crate::db::set_meta(&conn, &format!("volume.{vol2}.offline"), "1").unwrap();
        crate::db::set_meta(&conn, &format!("volume.{vol2}.sizes"), "partial").unwrap();
        let c = ro(&dir);
        let r = query_index(&c, "report_usb", &QueryFilter::default()).unwrap();
        assert!(r.results.is_empty());
        assert!(!r.stale && r.sizes_partial);
        let f = QueryFilter {
            include_offline: true,
            ..Default::default()
        };
        assert_eq!(query_index(&c, "report_usb", &f).unwrap().results.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn programs_and_frecency_rank_short_queries() {
        let (dir, conn) = db("rank");
        let vol = upsert_volume(&conn, r"C:\", Some(1), "usn", Some(1), Some(5), "idle").unwrap();
        put(
            &conn,
            vol,
            20,
            &file("code_notes.txt"),
            r"C:\docs\code_notes.txt",
        );
        put(
            &conn,
            vol,
            21,
            &file("code.lnk"),
            r"C:\sm\programs\code.lnk",
        );
        put(&conn, vol, 22, &file("code.txt"), r"C:\docs\code.txt");
        let c = ro(&dir);
        let roots = vec![ProgramRoot {
            key: r"c:\sm\programs".into(),
            recursive: true,
        }];
        let mut ctx = QueryContext {
            program_roots: roots.clone(),
            ..Default::default()
        };
        let r = query_with(&c, "code", &QueryFilter::default(), &mut ctx).unwrap();
        assert_eq!(r.results[0].name, "code.lnk");
        // frecency breaks ties inside a bucket
        let mut ctx = QueryContext::default();
        ctx.frecency
            .insert(fold::path_key(r"C:\docs\code_notes.txt"), 5.0);
        let r = query_with(&c, "code", &QueryFilter::default(), &mut ctx).unwrap();
        assert_eq!(r.results[0].name, "code_notes.txt");
        // pins beat everything
        ctx.pins.insert(fold::path_key(r"C:\docs\code.txt"));
        let r = query_with(&c, "code", &QueryFilter::default(), &mut ctx).unwrap();
        assert_eq!(r.results[0].name, "code.txt");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extras_match_by_acronym_and_dedupe() {
        let (dir, conn) = db("extras");
        let vol = upsert_volume(&conn, r"C:\", Some(1), "usn", Some(1), Some(5), "idle").unwrap();
        put(
            &conn,
            vol,
            20,
            &file("vsc_notes.txt"),
            r"C:\sm\vsc_notes.txt",
        );
        let c = ro(&dir);
        let extra = |name: &str, path: &str| QueryResultRow {
            volume_id: 0,
            frn: 0,
            name: name.into(),
            path: path.into(),
            kind: "file".into(),
            size: None,
            mtime: None,
            attrs: 0,
            match_kind: MatchKind::Literal,
        };
        let mut ctx = QueryContext {
            extras: vec![
                extra("vsc_notes.txt", r"C:\sm\vsc_notes.txt"),
                extra("Visual Studio Code.lnk", r"D:\other\Visual Studio Code.lnk"),
                extra("Vscode.lnk", r"D:\other\Vscode.lnk"),
            ],
            ..Default::default()
        };
        let r = query_with(&c, "vsc", &QueryFilter::default(), &mut ctx).unwrap();
        assert_eq!(
            names(&r),
            vec!["vsc_notes.txt", "Vscode.lnk", "Visual Studio Code.lnk"],
            "indexed row once, prefix before acronym"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    struct DenyDocs;
    impl AccessFilter for DenyDocs {
        fn can_list(&mut self, dir: &Path) -> bool {
            !dir.to_string_lossy().contains("docs")
        }
    }

    #[test]
    fn access_filter_drops_unlistable_parents() {
        let (dir, _w) = fixture("access");
        let c = ro(&dir);
        let mut deny = DenyDocs;
        let mut ctx = QueryContext {
            access: Some(&mut deny),
            ..Default::default()
        };
        let r = query_with(&c, "report", &QueryFilter::default(), &mut ctx).unwrap();
        assert_eq!(names(&r), vec!["reports"]);
        assert_eq!(r.filtered_by_access, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn exact_name_survives_the_fts_cap() {
        let (dir, conn) = db("ftscap");
        let vol = upsert_volume(&conn, r"C:\", Some(1), "usn", Some(1), Some(5), "idle").unwrap();
        conn.execute_batch("BEGIN").unwrap();
        // 450 prefix matches first in storage order, the exact name last. The default limit of
        // 50 gives a cap of 400, so the first FTS pass never reaches the exact row.
        for i in 0..450 {
            put(
                &conn,
                vol,
                100 + i,
                &file(&format!("common_{i:03}.txt")),
                &format!(r"C:\d\common_{i:03}.txt"),
            );
        }
        put(&conn, vol, 9_000, &file("common"), r"C:\d\common");
        // And a mid-name match that the priority pass must not promote above it.
        put(&conn, vol, 9_001, &file("xcommon"), r"C:\d\xcommon");
        conn.execute_batch("COMMIT").unwrap();
        let c = ro(&dir);
        let r = query_index(&c, "common", &QueryFilter::default()).unwrap();
        assert_eq!(r.results[0].name, "common", "exact match ranks first");
        assert!(r.more, "the list is still capped");
        assert!(r.total_hint.is_none());
        // Case and a longer term still work through the same pass.
        let r = query_index(&c, "COMMON_44", &QueryFilter::default()).unwrap();
        assert!(r.results.iter().all(|x| x.name.starts_with("common_44")));
        assert_eq!(r.results.len(), 10);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_fts_recovers_literal_matches_for_non_ascii_terms() {
        let (dir, conn) = db("fallback");
        let vol = upsert_volume(&conn, r"C:\", Some(1), "usn", Some(1), Some(5), "idle").unwrap();
        // Rows present in tachyon_files but missing from FTS: only a scan can find them.
        for (frn, name) in [
            (30, "lonely_file.txt"),
            (31, "Ångström notes.txt"),
            (32, "Straße notes.txt"),
        ] {
            conn.execute(
                "INSERT INTO tachyon_files VALUES (?1,?2,5,?3,1,'file',1,1,0)",
                params![vol, frn, name],
            )
            .unwrap();
        }
        let c = ro(&dir);
        // An ASCII literal requires an FTS entry.
        let r = query_index(&c, "lonely_file", &QueryFilter::default()).unwrap();
        assert!(r.results.is_empty());
        assert_eq!(r.total_hint, Some(0));
        // The accented term still folds to an ASCII literal.
        let r = query_index(&c, "ångström", &QueryFilter::default()).unwrap();
        assert!(r.results.is_empty());
        // The tokenizer and tachyon_match can disagree on a term that stays non-ASCII.
        let r = query_index(&c, "straße", &QueryFilter::default()).unwrap();
        assert_eq!(names(&r), vec!["Straße notes.txt"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_volume_in_error_marks_the_response_stale() {
        let (dir, conn) = fixture("errorstate");
        let c = ro(&dir);
        assert!(
            !query_index(&c, "report", &QueryFilter::default())
                .unwrap()
                .stale
        );
        conn.execute("UPDATE tachyon_volumes SET state = 'error'", [])
            .unwrap();
        assert!(
            query_index(&c, "report", &QueryFilter::default())
                .unwrap()
                .stale
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn offline_volume_does_not_mark_query_stale() {
        let (dir, conn) = fixture("offlinestale");
        let off = upsert_volume(&conn, r"E:\", Some(2), "walk", None, Some(1), "stale").unwrap();
        crate::db::set_meta(&conn, &format!("volume.{off}.offline"), "1").unwrap();
        let c = ro(&dir);
        let r = query_index(&c, "report", &QueryFilter::default()).unwrap();
        assert!(!r.stale, "offline stale volume must not mark query stale");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_and_operator_only_noise_is_empty() {
        let (dir, _w) = fixture("empty");
        let c = ro(&dir);
        let r = query_index(&c, "   ", &QueryFilter::default()).unwrap();
        assert!(r.results.is_empty() && !r.more);
        assert_eq!(r.total_hint, Some(0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn root_filter_respects_path_boundary() {
        let (dir, conn) = db("root_boundary");
        let vol = upsert_volume(&conn, r"C:\", Some(1), "usn", Some(1), Some(5), "idle").unwrap();
        put(
            &conn,
            vol,
            6,
            &Seed {
                parent: 5,
                kind: "dir",
                size: None,
                ..file("Users")
            },
            r"C:\Users",
        );
        put(
            &conn,
            vol,
            7,
            &Seed {
                parent: 6,
                kind: "dir",
                size: None,
                ..file("ma")
            },
            r"C:\Users\ma",
        );
        put(
            &conn,
            vol,
            8,
            &Seed {
                parent: 6,
                kind: "dir",
                size: None,
                ..file("maria")
            },
            r"C:\Users\maria",
        );
        put(
            &conn,
            vol,
            20,
            &Seed {
                parent: 7,
                ..file("notes.txt")
            },
            r"C:\Users\ma\notes.txt",
        );
        put(
            &conn,
            vol,
            21,
            &Seed {
                parent: 8,
                ..file("notes.txt")
            },
            r"C:\Users\maria\notes.txt",
        );
        let c = ro(&dir);
        let f = QueryFilter {
            root: Some(r"C:\Users\ma".to_string()),
            ..Default::default()
        };
        let r = query_index(&c, "notes", &f).unwrap();
        assert_eq!(r.results.len(), 1);
        assert_eq!(r.results[0].path, r"C:\Users\ma\notes.txt");

        let exact = query_index(&c, "ma", &f).unwrap();
        assert_eq!(exact.results.len(), 1);
        assert_eq!(exact.results[0].path, r"C:\Users\ma");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
