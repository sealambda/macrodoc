// SPDX-License-Identifier: MPL-2.0

//! Local-first vault gallery queries: structured filters, ranked search, and cursor pagination.

use std::collections::HashMap;

use rusqlite::{Connection, types::Value};
use serde::{Deserialize, Serialize};

use crate::db::{DocumentOrigin, StorageError};
use crate::query_parser::merge_query_filter;
use crate::search::rank_rrf;

pub const OCR_PENDING_TAG: &str = "macrodoc:ocr-pending";
pub const OCR_REVIEW_NEEDED_TAG: &str = "macrodoc:ocr-review-needed";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DocumentQueryFilter {
    pub query: String,
    pub needs_review_only: bool,
    pub has_barcode_only: bool,
    pub tag: Option<String>,
    pub origin: Option<DocumentOrigin>,
    pub date_from: Option<String>,
    pub date_to: Option<String>,
    pub min_amount_minor: Option<i64>,
    pub max_amount_minor: Option<i64>,
    pub currency: Option<String>,
    pub reference_date_iso: Option<String>,
    pub cursor_doc_date: Option<String>,
    pub cursor_doc_rowid: Option<i64>,
    pub limit: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentListItem {
    pub doc_rowid: i64,
    pub doc_id: String,
    pub title: String,
    pub doc_date: String,
    pub page_count: u32,
    pub origin: DocumentOrigin,
    pub has_embedded_af: bool,
    pub has_digital_sig: bool,
    pub local_pdf_resident: bool,
    pub has_page1_preview: bool,
    pub needs_review: bool,
    pub ocr_pending: bool,
    pub tags: Vec<String>,
    pub primary_total_display: Option<String>,
    pub snippet: String,
    pub rrf_score: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentQueryPage {
    pub items: Vec<DocumentListItem>,
    pub next_cursor_doc_date: Option<String>,
    pub next_cursor_doc_rowid: Option<i64>,
    pub has_more: bool,
}

fn format_minor_money(currency: Option<&str>, minor: i64, scale: i64) -> String {
    let sc = scale.clamp(0, 6) as u32;
    let neg = minor < 0;
    let abs = minor.unsigned_abs();
    let div = 10u64.pow(sc);
    let whole = abs / div;
    let frac = abs % div;
    let sign = if neg { "-" } else { "" };
    let cur = currency.unwrap_or("").trim();
    let num = if sc == 0 {
        format!("{sign}{whole}")
    } else {
        format!("{sign}{whole}.{frac:0width$}", width = sc as usize)
    };
    if cur.is_empty() {
        num
    } else {
        format!("{cur} {num}")
    }
}

fn build_filter_where_clause(filter: &DocumentQueryFilter) -> (String, Vec<Value>) {
    let mut clauses: Vec<String> = Vec::new();
    let mut binds: Vec<Value> = Vec::new();

    if filter.needs_review_only {
        clauses.push(format!(
            "(EXISTS(SELECT 1 FROM extracted_fields ef WHERE ef.doc_id = d.doc_id AND ef.status = 'NEEDS_REVIEW' AND ef.review_state = 'machine') \
              OR EXISTS(SELECT 1 FROM document_tags dt WHERE dt.doc_id = d.doc_id AND dt.tag = '{OCR_REVIEW_NEEDED_TAG}'))"
        ));
    }
    if filter.has_barcode_only {
        clauses.push(
            "EXISTS(SELECT 1 FROM document_barcodes db WHERE db.doc_id = d.doc_id)".to_owned(),
        );
    }
    if let Some(ref tag) = filter.tag
        && !tag.trim().is_empty()
    {
        binds.push(Value::Text(tag.trim().to_owned()));
        clauses.push(format!(
            "EXISTS(SELECT 1 FROM document_tags dt WHERE dt.doc_id = d.doc_id AND lower(dt.tag) = lower(?{}))",
            binds.len()
        ));
    }
    if let Some(origin) = filter.origin {
        binds.push(Value::Text(origin.as_str().to_owned()));
        clauses.push(format!("d.origin = ?{}", binds.len()));
    }
    if let Some(ref df) = filter.date_from
        && !df.trim().is_empty()
    {
        binds.push(Value::Text(df.trim().to_owned()));
        clauses.push(format!("d.doc_date >= ?{}", binds.len()));
    }
    if let Some(ref dt) = filter.date_to
        && !dt.trim().is_empty()
    {
        binds.push(Value::Text(dt.trim().to_owned()));
        clauses.push(format!("d.doc_date <= ?{}", binds.len()));
    }
    if filter.min_amount_minor.is_some()
        || filter.max_amount_minor.is_some()
        || filter
            .currency
            .as_deref()
            .is_some_and(|c| !c.trim().is_empty())
    {
        let mut sub = vec![
            "ef.doc_id = d.doc_id".to_owned(),
            "ef.amount_minor_units IS NOT NULL".to_owned(),
            "ef.review_state != 'user_dismissed'".to_owned(),
        ];
        if let Some(min_v) = filter.min_amount_minor {
            binds.push(Value::Integer(min_v));
            sub.push(format!("ef.amount_minor_units >= ?{}", binds.len()));
        }
        if let Some(max_v) = filter.max_amount_minor {
            binds.push(Value::Integer(max_v));
            sub.push(format!("ef.amount_minor_units <= ?{}", binds.len()));
        }
        if let Some(ref cur) = filter.currency
            && !cur.trim().is_empty()
        {
            binds.push(Value::Text(cur.trim().to_ascii_uppercase()));
            sub.push(format!("upper(ef.currency_code) = ?{}", binds.len()));
        }
        clauses.push(format!(
            "EXISTS(SELECT 1 FROM extracted_fields ef WHERE {})",
            sub.join(" AND ")
        ));
    }

    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    (where_sql, binds)
}

fn load_tags_map(
    conn: &Connection,
    doc_ids: &[String],
) -> Result<HashMap<String, Vec<String>>, StorageError> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    if doc_ids.is_empty() {
        return Ok(map);
    }
    let placeholders = (1..=doc_ids.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "SELECT doc_id, tag FROM document_tags WHERE doc_id IN ({placeholders}) ORDER BY tag ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let params_vec: Vec<Value> = doc_ids.iter().cloned().map(Value::Text).collect();
    let rows = stmt.query_map(rusqlite::params_from_iter(params_vec), |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (doc_id, tag) = row?;
        map.entry(doc_id).or_default().push(tag);
    }
    Ok(map)
}

fn map_list_row(r: &rusqlite::Row<'_>, rrf_score: f64) -> rusqlite::Result<DocumentListItem> {
    let origin_str: String = r.get(5)?;
    let total_cur: Option<String> = r.get(12)?;
    let total_minor: Option<i64> = r.get(13)?;
    let total_scale: Option<i64> = r.get(14)?;
    let primary_total_display =
        total_minor.map(|m| format_minor_money(total_cur.as_deref(), m, total_scale.unwrap_or(2)));
    Ok(DocumentListItem {
        doc_rowid: r.get(0)?,
        doc_id: r.get(1)?,
        title: r.get(2)?,
        doc_date: r.get(3)?,
        page_count: r.get::<_, i64>(4)?.max(1) as u32,
        origin: DocumentOrigin::parse(&origin_str),
        has_embedded_af: r.get::<_, i64>(6)? != 0,
        has_digital_sig: r.get::<_, i64>(7)? != 0,
        local_pdf_resident: r.get::<_, i64>(8)? != 0,
        has_page1_preview: r.get::<_, i64>(9)? != 0,
        needs_review: r.get::<_, i64>(10)? != 0,
        ocr_pending: r.get::<_, i64>(11)? != 0,
        tags: Vec::new(),
        primary_total_display,
        snippet: r.get::<_, Option<String>>(15)?.unwrap_or_default(),
        rrf_score,
    })
}

const LIST_SELECT_COLS: &str = "
    d.doc_rowid,
    d.doc_id,
    d.title,
    d.doc_date,
    d.page_count,
    d.origin,
    d.has_embedded_af,
    d.has_digital_sig,
    d.local_pdf_resident,
    EXISTS(SELECT 1 FROM document_pages p WHERE p.doc_id = d.doc_id AND p.page_num = 1 AND p.preview_sha256 IS NOT NULL) AS has_prev,
    (EXISTS(SELECT 1 FROM extracted_fields ef WHERE ef.doc_id = d.doc_id AND ef.status = 'NEEDS_REVIEW' AND ef.review_state = 'machine')
     OR EXISTS(SELECT 1 FROM document_tags dt WHERE dt.doc_id = d.doc_id AND dt.tag = 'macrodoc:ocr-review-needed')) AS needs_rev,
    EXISTS(SELECT 1 FROM document_tags dt WHERE dt.doc_id = d.doc_id AND dt.tag = 'macrodoc:ocr-pending') AS ocr_pend,
    (SELECT ef.currency_code FROM extracted_fields ef
      WHERE ef.doc_id = d.doc_id AND ef.field_kind = 'total_amount' AND ef.review_state != 'user_dismissed' AND ef.amount_minor_units IS NOT NULL
      ORDER BY CASE ef.status WHEN 'VERIFIED' THEN 0 ELSE 1 END, ef.field_id ASC LIMIT 1) AS total_cur,
    (SELECT ef.amount_minor_units FROM extracted_fields ef
      WHERE ef.doc_id = d.doc_id AND ef.field_kind = 'total_amount' AND ef.review_state != 'user_dismissed' AND ef.amount_minor_units IS NOT NULL
      ORDER BY CASE ef.status WHEN 'VERIFIED' THEN 0 ELSE 1 END, ef.field_id ASC LIMIT 1) AS total_minor,
    (SELECT ef.decimal_scale FROM extracted_fields ef
      WHERE ef.doc_id = d.doc_id AND ef.field_kind = 'total_amount' AND ef.review_state != 'user_dismissed' AND ef.amount_minor_units IS NOT NULL
      ORDER BY CASE ef.status WHEN 'VERIFIED' THEN 0 ELSE 1 END, ef.field_id ASC LIMIT 1) AS total_scale,
    (SELECT substr(p.ocr_plain_text, 1, 160) FROM document_pages p WHERE p.doc_id = d.doc_id ORDER BY p.page_num ASC LIMIT 1) AS snippet
";

/// Queries the vault for either the recent gallery (`query` empty after Tier-0 natural-language
/// facet/date/amount extraction, keyset-paginated on `(doc_date DESC, doc_rowid DESC)`) or ranked
/// FTS5 + trigram RRF search filtered by merged structured predicates. A ranked page continues after
/// the cursor document; it is empty when that document no longer matches.
pub fn query_documents(
    conn: &Connection,
    filter: &DocumentQueryFilter,
) -> Result<DocumentQueryPage, StorageError> {
    let limit = if filter.limit == 0 {
        30
    } else {
        filter.limit.clamp(1, 100)
    };
    let effective = merge_query_filter(filter);
    let trimmed_q = effective.query.trim();

    let (mut items, has_more) = if trimmed_q.is_empty() {
        query_recent_gallery(conn, &effective, limit)?
    } else {
        query_ranked_search(conn, &effective, trimmed_q, limit)?
    };

    let doc_ids: Vec<String> = items.iter().map(|it| it.doc_id.clone()).collect();
    let mut tags_map = load_tags_map(conn, &doc_ids)?;
    for item in &mut items {
        if let Some(tags) = tags_map.remove(&item.doc_id) {
            item.tags = tags;
        }
    }

    let (next_cursor_doc_date, next_cursor_doc_rowid) = if has_more {
        items
            .last()
            .map(|last| (Some(last.doc_date.clone()), Some(last.doc_rowid)))
            .unwrap_or((None, None))
    } else {
        (None, None)
    };

    Ok(DocumentQueryPage {
        items,
        next_cursor_doc_date,
        next_cursor_doc_rowid,
        has_more,
    })
}

fn query_recent_gallery(
    conn: &Connection,
    filter: &DocumentQueryFilter,
    limit: usize,
) -> Result<(Vec<DocumentListItem>, bool), StorageError> {
    let (mut where_sql, mut binds) = build_filter_where_clause(filter);
    if let (Some(c_date), Some(c_rowid)) =
        (filter.cursor_doc_date.as_deref(), filter.cursor_doc_rowid)
    {
        binds.push(Value::Text(c_date.to_owned()));
        let idx_date = binds.len();
        binds.push(Value::Integer(c_rowid));
        let idx_rowid = binds.len();
        let cursor_clause = format!(
            "(d.doc_date < ?{idx_date} OR (d.doc_date = ?{idx_date} AND d.doc_rowid < ?{idx_rowid}))"
        );
        if where_sql.is_empty() {
            where_sql = format!("WHERE {cursor_clause}");
        } else {
            where_sql.push_str(&format!(" AND {cursor_clause}"));
        }
    }
    binds.push(Value::Integer((limit + 1) as i64));
    let limit_idx = binds.len();
    let sql = format!(
        "SELECT {LIST_SELECT_COLS} FROM documents d {where_sql} ORDER BY d.doc_date DESC, d.doc_rowid DESC LIMIT ?{limit_idx}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut items: Vec<DocumentListItem> = stmt
        .query_map(rusqlite::params_from_iter(binds), |r| map_list_row(r, 0.0))?
        .collect::<Result<Vec<_>, _>>()?;
    let has_more = items.len() > limit;
    items.truncate(limit);
    Ok((items, has_more))
}

fn query_ranked_search(
    conn: &Connection,
    filter: &DocumentQueryFilter,
    trimmed_q: &str,
    limit: usize,
) -> Result<(Vec<DocumentListItem>, bool), StorageError> {
    let ranked = rank_rrf(conn, trimmed_q, -1)?;
    let start = match filter.cursor_doc_rowid {
        Some(cursor) => ranked
            .iter()
            .position(|row| row.doc_rowid == cursor)
            .map_or(ranked.len(), |pos| pos + 1),
        None => 0,
    };
    let (where_sql, filter_binds) = build_filter_where_clause(filter);
    let joiner = if where_sql.is_empty() { "WHERE" } else { "AND" };

    // Filters run on every match in rank order, so a rare match far down the ranking still shows.
    let mut items: Vec<DocumentListItem> = Vec::new();
    for chunk in ranked.get(start..).unwrap_or_default().chunks(200) {
        let score_by_rowid: HashMap<i64, f64> = chunk
            .iter()
            .map(|row| (row.doc_rowid, row.rrf_score))
            .collect();
        let mut binds = filter_binds.clone();
        binds.extend(chunk.iter().map(|row| Value::Integer(row.doc_rowid)));
        let placeholders = (filter_binds.len() + 1..=binds.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT {LIST_SELECT_COLS} FROM documents d {where_sql} {joiner} d.doc_rowid IN ({placeholders})"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut found: Vec<DocumentListItem> = stmt
            .query_map(rusqlite::params_from_iter(binds), |r| {
                let rowid: i64 = r.get(0)?;
                map_list_row(r, score_by_rowid.get(&rowid).copied().unwrap_or(0.0))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        // Same order as `rank_rrf`, which the cursor position relies on.
        found.sort_by(|a, b| {
            b.rrf_score
                .total_cmp(&a.rrf_score)
                .then_with(|| a.doc_rowid.cmp(&b.doc_rowid))
        });
        items.append(&mut found);
        if items.len() > limit {
            break;
        }
    }
    let has_more = items.len() > limit;
    items.truncate(limit);
    Ok((items, has_more))
}

/// Lists all distinct tags currently used across documents in the vault, sorted alphabetically.
pub fn list_all_tags(conn: &Connection) -> Result<Vec<String>, StorageError> {
    let mut stmt = conn.prepare("SELECT DISTINCT tag FROM document_tags ORDER BY tag ASC")?;
    let tags = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(tags)
}
