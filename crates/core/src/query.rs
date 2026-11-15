//! Trigram FTS5 + short-query fallback query engine over read-only `sugu.sqlite`.

use rusqlite::{params, Connection};
use serde::Serialize;

use crate::db::map_sqlite_err;
use crate::exit::Result;
use crate::rank::{cmp_hits, score_name, MatchTier, SearchHit};

#[derive(Debug, Clone, Default)]
pub struct QueryFilter {
    pub limit: usize,
    pub kind: Option<String>,
    pub root: Option<String>,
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
}

#[derive(Debug, Clone, Serialize)]
pub struct QueryResponse {
    pub stale: bool,
    pub results: Vec<QueryResultRow>,
}

pub fn query_index(
    conn: &Connection,
    raw_query: &str,
    filter: &QueryFilter,
) -> Result<QueryResponse> {
    let trimmed = raw_query.trim();
    let stale: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM tachyon_volumes WHERE state = 'stale')",
            [],
            |r| r.get(0),
        )
        .map_err(map_sqlite_err)?;

    if trimmed.is_empty() {
        return Ok(QueryResponse {
            stale,
            results: Vec::new(),
        });
    }

    let limit = if filter.limit == 0 { 50 } else { filter.limit };
    let candidate_cap = (limit * 8).clamp(200, 4_000) as i64;
    let use_trigram = trimmed.chars().count() >= 3;

    let mut raw_hits: Vec<SearchHit> = if use_trigram {
        query_trigram_candidates(conn, trimmed, candidate_cap)?
    } else {
        query_like_candidates(conn, trimmed, candidate_cap)?
    };

    // Fallback to LIKE if trigram returned nothing (for Unicode punctuation edge cases).
    if raw_hits.is_empty() && use_trigram {
        raw_hits = query_like_candidates(conn, trimmed, candidate_cap)?;
    }

    let kind_filter = filter.kind.as_deref();
    let root_filter = filter
        .root
        .as_deref()
        .map(|r| r.trim_end_matches(['\\', '/']).to_lowercase());

    raw_hits.retain(|hit| {
        if let Some(k) = kind_filter {
            if !hit.kind.eq_ignore_ascii_case(k) {
                return false;
            }
        }
        if let Some(ref root) = root_filter {
            let p_lower = hit.path.to_lowercase();
            if !p_lower.starts_with(root) {
                return false;
            }
        }
        true
    });

    raw_hits.sort_by(cmp_hits);
    raw_hits.truncate(limit);

    let results = raw_hits
        .into_iter()
        .map(|h| QueryResultRow {
            volume_id: h.volume_id,
            frn: h.frn,
            name: h.name,
            path: h.path,
            kind: h.kind,
            size: h.size,
            mtime: h.mtime,
        })
        .collect();

    Ok(QueryResponse { stale, results })
}

fn query_trigram_candidates(
    conn: &Connection,
    query: &str,
    candidate_cap: i64,
) -> Result<Vec<SearchHit>> {
    let escaped = query.replace('"', "\"\"");
    let fts_expr = format!("\"{escaped}\"");
    let mut stmt = conn
        .prepare(
            "SELECT f.volume_id, f.frn, f.name, fts.path, f.kind, f.size, f.mtime
             FROM tachyon_fts fts
             JOIN tachyon_files f ON f.volume_id = fts.volume_id AND f.frn = fts.frn
             WHERE tachyon_fts MATCH ?1
             LIMIT ?2",
        )
        .map_err(map_sqlite_err)?;
    collect_scored_rows(&mut stmt, params![fts_expr, candidate_cap], query)
}

fn query_like_candidates(
    conn: &Connection,
    query: &str,
    candidate_cap: i64,
) -> Result<Vec<SearchHit>> {
    let folded = query.to_lowercase();
    let escaped_like = folded
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    let pattern = format!("%{escaped_like}%");
    let mut stmt = conn
        .prepare(
            "SELECT f.volume_id, f.frn, f.name, fts.path, f.kind, f.size, f.mtime
             FROM tachyon_fts fts
             JOIN tachyon_files f ON f.volume_id = fts.volume_id AND f.frn = fts.frn
             WHERE lower(f.name) LIKE ?1 ESCAPE '\\'
             LIMIT ?2",
        )
        .map_err(map_sqlite_err)?;
    collect_scored_rows(&mut stmt, params![pattern, candidate_cap], query)
}

fn collect_scored_rows<P: rusqlite::Params>(
    stmt: &mut rusqlite::Statement<'_>,
    params: P,
    query: &str,
) -> Result<Vec<SearchHit>> {
    let rows = stmt
        .query_map(params, |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, Option<i64>>(6)?,
            ))
        })
        .map_err(map_sqlite_err)?;

    let mut out = Vec::new();
    for row in rows {
        let (volume_id, frn, name, path, kind, size, mtime) = row.map_err(map_sqlite_err)?;
        let tier = score_name(&name, query).unwrap_or(MatchTier::Substring);
        out.push(SearchHit {
            volume_id,
            frn,
            name,
            path,
            kind,
            size,
            mtime,
            tier,
        });
    }
    Ok(out)
}
