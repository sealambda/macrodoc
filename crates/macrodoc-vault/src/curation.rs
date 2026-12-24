// SPDX-License-Identifier: MPL-2.0

//! Local-first vault gallery queries, document inspector reads, metadata/tag curation,
//! human confirmation of `CANDIDATE_PREFILL`/`NEEDS_REVIEW` fields, lazy WebP preview
//! caching, ULID-free share filenames, and real `secure_delete` + FTS5 tombstone erasure.

use std::collections::HashMap;

use macrodoc_imaging::ExtractionStatus;
use rusqlite::{Connection, OptionalExtension, params, types::Value};
use serde::{Deserialize, Serialize};

use crate::cas::{ArtifactKind, CasStore};
use crate::db::{DocumentOrigin, FieldReviewState, StorageError, reindex_document};
use crate::field_edit::normalize_edited_field;
use crate::query_parser::{CivilDate, merge_query_filter, parse_iso_ymd};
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedFieldView {
    pub field_id: i64,
    pub field_kind: String,
    pub status: ExtractionStatus,
    pub review_state: FieldReviewState,
    pub verbatim_ocr_span: String,
    pub user_override_value: Option<String>,
    pub currency_code: Option<String>,
    pub amount_minor_units: Option<i64>,
    pub decimal_scale: Option<i64>,
    pub norm_date: Option<String>,
    pub norm_code: Option<String>,
    pub page_num: u32,
    pub validator_passed: String,
    pub reviewed_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BarcodeView {
    pub barcode_id: i64,
    pub page_num: u32,
    pub symbology: String,
    pub raw_payload: String,
    pub has_raw_bytes: bool,
    pub has_mandatory_checksum: bool,
    pub parity_verified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentDetail {
    pub doc_id: String,
    pub title: String,
    pub slug: String,
    pub doc_date: String,
    pub correspondent_name: Option<String>,
    pub doc_type_name: Option<String>,
    pub page_count: u32,
    pub origin: DocumentOrigin,
    pub has_embedded_af: bool,
    pub has_digital_sig: bool,
    pub local_pdf_resident: bool,
    pub pdf_bytes_len: u64,
    pub sync_filename_stem: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub tags: Vec<String>,
    pub needs_review: bool,
    pub ocr_pending: bool,
    pub fields: Vec<ExtractedFieldView>,
    pub barcodes: Vec<BarcodeView>,
    pub page_preview_available: Vec<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MetadataUpdateRequest {
    pub title: Option<String>,
    pub doc_date: Option<String>,
    pub correspondent_name: Option<String>,
    pub doc_type_name: Option<String>,
    pub tags: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FieldReviewAction {
    Confirm,
    Edit { value: String },
    Dismiss,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteDocumentOutcome {
    pub deleted: bool,
    pub tombstoned_blobs: usize,
    pub reclaimed_bytes: u64,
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

fn slugify_local(title: &str) -> String {
    let clean: String = title
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = clean.trim_matches('-');
    if trimmed.is_empty() {
        "scan".to_owned()
    } else {
        trimmed.chars().take(48).collect()
    }
}

/// Builds a clean, ULID-free, filesystem-safe share filename (`YYYY-MM-DD_Title.pdf`).
#[must_use]
pub fn suggest_clean_share_filename(title: &str, doc_date: &str) -> String {
    let date_clean = doc_date.trim();
    let mut stem = String::new();
    let mut prev_sep = false;
    for ch in title.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            stem.push(ch);
            prev_sep = false;
        } else if (ch.is_whitespace() || ch == '-' || ch == '_') && !prev_sep && !stem.is_empty() {
            stem.push('-');
            prev_sep = true;
        }
        if stem.len() >= 60 {
            break;
        }
    }
    let stem = stem.trim_matches('-');
    let safe_stem = if stem.is_empty() { "Document" } else { stem };
    if date_clean.len() == 10
        && date_clean.as_bytes()[4] == b'-'
        && date_clean.as_bytes()[7] == b'-'
    {
        format!("{date_clean}_{safe_stem}.pdf")
    } else {
        format!("{safe_stem}.pdf")
    }
}

fn validate_iso_date(raw: &str) -> Result<String, StorageError> {
    parse_iso_ymd(raw).map(CivilDate::to_iso).ok_or_else(|| {
        StorageError::InvalidInput(format!(
            "doc_date must be a real date in YYYY-MM-DD form, got '{}'",
            raw.trim()
        ))
    })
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

/// Loads full metadata, tags, extracted fields, barcodes, and per-page preview availability.
pub fn get_document_detail(
    conn: &Connection,
    doc_id: &str,
) -> Result<Option<DocumentDetail>, StorageError> {
    let clean_id = doc_id.trim();
    let row_opt = conn
        .query_row(
            "SELECT d.doc_id, d.title, d.slug, d.doc_date, d.correspondent_name, d.doc_type_name,
                    d.page_count, d.origin, d.has_embedded_af, d.has_digital_sig,
                    d.local_pdf_resident, COALESCE(c.plaintext_bytes, 0),
                    d.sync_filename_stem, d.created_at_ms, d.updated_at_ms
             FROM documents d
             LEFT JOIN cas_blobs c ON c.sha256 = d.pdf_sha256
             WHERE d.doc_id = ?1",
            params![clean_id],
            |r| {
                let origin_str: String = r.get(7)?;
                Ok(DocumentDetail {
                    doc_id: r.get(0)?,
                    title: r.get(1)?,
                    slug: r.get(2)?,
                    doc_date: r.get(3)?,
                    correspondent_name: r.get(4)?,
                    doc_type_name: r.get(5)?,
                    page_count: r.get::<_, i64>(6)?.max(1) as u32,
                    origin: DocumentOrigin::parse(&origin_str),
                    has_embedded_af: r.get::<_, i64>(8)? != 0,
                    has_digital_sig: r.get::<_, i64>(9)? != 0,
                    local_pdf_resident: r.get::<_, i64>(10)? != 0,
                    pdf_bytes_len: r.get::<_, i64>(11)?.max(0) as u64,
                    sync_filename_stem: r.get(12)?,
                    created_at_ms: r.get(13)?,
                    updated_at_ms: r.get(14)?,
                    tags: Vec::new(),
                    needs_review: false,
                    ocr_pending: false,
                    fields: Vec::new(),
                    barcodes: Vec::new(),
                    page_preview_available: Vec::new(),
                })
            },
        )
        .optional()?;
    let Some(mut detail) = row_opt else {
        return Ok(None);
    };

    {
        let mut stmt =
            conn.prepare("SELECT tag FROM document_tags WHERE doc_id = ?1 ORDER BY tag ASC")?;
        detail.tags = stmt
            .query_map(params![clean_id], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
    }
    {
        let mut stmt = conn.prepare(
            "SELECT field_id, field_kind, status, review_state, verbatim_ocr_span,
                    user_override_value, currency_code, amount_minor_units, decimal_scale,
                    norm_date, norm_code, page_num, validator_passed, reviewed_at_ms
             FROM extracted_fields
             WHERE doc_id = ?1
             ORDER BY page_num ASC, field_id ASC",
        )?;
        detail.fields = stmt
            .query_map(params![clean_id], |r| {
                let status_str: String = r.get(2)?;
                let rev_str: String = r.get(3)?;
                Ok(ExtractedFieldView {
                    field_id: r.get(0)?,
                    field_kind: r.get(1)?,
                    status: ExtractionStatus::from_db_str(&status_str)
                        .unwrap_or(ExtractionStatus::NeedsReview),
                    review_state: FieldReviewState::parse(&rev_str),
                    verbatim_ocr_span: r.get(4)?,
                    user_override_value: r.get(5)?,
                    currency_code: r.get(6)?,
                    amount_minor_units: r.get(7)?,
                    decimal_scale: r.get(8)?,
                    norm_date: r.get(9)?,
                    norm_code: r.get(10)?,
                    page_num: r.get::<_, i64>(11)?.max(1) as u32,
                    validator_passed: r.get(12)?,
                    reviewed_at_ms: r.get(13)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
    }
    {
        let mut stmt = conn.prepare(
            "SELECT barcode_id, page_num, symbology, raw_payload, raw_bytes IS NOT NULL,
                    has_mandatory_checksum, parity_verified
             FROM document_barcodes
             WHERE doc_id = ?1
             ORDER BY page_num ASC, barcode_id ASC",
        )?;
        detail.barcodes = stmt
            .query_map(params![clean_id], |r| {
                Ok(BarcodeView {
                    barcode_id: r.get(0)?,
                    page_num: r.get::<_, i64>(1)?.max(1) as u32,
                    symbology: r.get(2)?,
                    raw_payload: r.get(3)?,
                    has_raw_bytes: r.get::<_, i64>(4)? != 0,
                    has_mandatory_checksum: r.get::<_, i64>(5)? != 0,
                    parity_verified: r.get::<_, i64>(6)? != 0,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
    }
    {
        let mut stmt = conn.prepare(
            "SELECT preview_sha256 IS NOT NULL FROM document_pages WHERE doc_id = ?1 ORDER BY page_num ASC",
        )?;
        detail.page_preview_available = stmt
            .query_map(params![clean_id], |r| Ok(r.get::<_, i64>(0)? != 0))?
            .collect::<Result<Vec<_>, _>>()?;
    }

    detail.ocr_pending = detail.tags.iter().any(|t| t == OCR_PENDING_TAG);
    detail.needs_review = detail.tags.iter().any(|t| t == OCR_REVIEW_NEEDED_TAG)
        || detail.fields.iter().any(|f| {
            f.status == ExtractionStatus::NeedsReview && f.review_state == FieldReviewState::Machine
        });

    Ok(Some(detail))
}

/// Updates user-editable local document metadata (title, date, correspondent, type, tags) without
/// mutating the archival PDF or frozen `sync_filename_stem`, then atomically re-indexes FTS5.
pub fn update_document_metadata(
    conn: &mut Connection,
    doc_id: &str,
    update: &MetadataUpdateRequest,
    now_ms: i64,
) -> Result<DocumentDetail, StorageError> {
    let clean_id = doc_id.trim();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let Some(doc_rowid): Option<i64> = tx
        .query_row(
            "SELECT doc_rowid FROM documents WHERE doc_id = ?1",
            params![clean_id],
            |r| r.get(0),
        )
        .optional()?
    else {
        return Err(StorageError::InvalidInput(format!(
            "document not found: {clean_id}"
        )));
    };

    if let Some(ref raw_title) = update.title {
        let title = raw_title.trim();
        if title.is_empty() {
            return Err(StorageError::InvalidInput(
                "title must be non-empty".to_owned(),
            ));
        }
        let slug = slugify_local(title);
        tx.execute(
            "UPDATE documents SET title = ?2, slug = ?3, updated_at_ms = ?4 WHERE doc_id = ?1",
            params![clean_id, title, slug, now_ms],
        )?;
    }
    if let Some(ref raw_date) = update.doc_date {
        let date = validate_iso_date(raw_date)?;
        tx.execute(
            "UPDATE documents SET doc_date = ?2, updated_at_ms = ?3 WHERE doc_id = ?1",
            params![clean_id, date, now_ms],
        )?;
    }
    if let Some(ref raw_corr) = update.correspondent_name {
        let val = raw_corr.trim();
        let opt = (!val.is_empty()).then_some(val);
        tx.execute(
            "UPDATE documents SET correspondent_name = ?2, updated_at_ms = ?3 WHERE doc_id = ?1",
            params![clean_id, opt, now_ms],
        )?;
    }
    if let Some(ref raw_type) = update.doc_type_name {
        let val = raw_type.trim();
        let opt = (!val.is_empty()).then_some(val);
        tx.execute(
            "UPDATE documents SET doc_type_name = ?2, updated_at_ms = ?3 WHERE doc_id = ?1",
            params![clean_id, opt, now_ms],
        )?;
    }
    if let Some(ref tags) = update.tags {
        tx.execute(
            "DELETE FROM document_tags WHERE doc_id = ?1",
            params![clean_id],
        )?;
        for t in tags {
            let trimmed = t.trim();
            if !trimmed.is_empty() {
                tx.execute(
                    "INSERT OR IGNORE INTO document_tags (doc_id, tag) VALUES (?1, ?2)",
                    params![clean_id, trimmed],
                )?;
            }
        }
        tx.execute(
            "UPDATE documents SET updated_at_ms = ?2 WHERE doc_id = ?1",
            params![clean_id, now_ms],
        )?;
    }

    reindex_document(&tx, doc_rowid)?;
    tx.commit()?;

    get_document_detail(conn, clean_id)?.ok_or_else(|| {
        StorageError::InvalidInput(format!("document missing after update: {clean_id}"))
    })
}

/// Applies human curation (`Confirm`, `Edit`, or `Dismiss`) to an extracted field in SQLCipher
/// without altering the archival PDF, clears `macrodoc:ocr-review-needed` when all hazards are
/// resolved, and re-indexes FTS5. `Confirm` and `Dismiss` keep the value of an earlier edit.
pub fn review_extracted_field(
    conn: &mut Connection,
    doc_id: &str,
    field_id: i64,
    action: &FieldReviewAction,
    now_ms: i64,
) -> Result<DocumentDetail, StorageError> {
    let clean_id = doc_id.trim();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let Some(doc_rowid): Option<i64> = tx
        .query_row(
            "SELECT doc_rowid FROM documents WHERE doc_id = ?1",
            params![clean_id],
            |r| r.get(0),
        )
        .optional()?
    else {
        return Err(StorageError::InvalidInput(format!(
            "document not found: {clean_id}"
        )));
    };

    let (state, override_val): (FieldReviewState, Option<String>) = match action {
        FieldReviewAction::Confirm => (FieldReviewState::UserConfirmed, None),
        FieldReviewAction::Edit { value } => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Err(StorageError::InvalidInput(
                    "edited field value must be non-empty".to_owned(),
                ));
            }
            (FieldReviewState::UserEdited, Some(trimmed.to_owned()))
        }
        FieldReviewAction::Dismiss => (FieldReviewState::UserDismissed, None),
    };

    let updated = tx.execute(
        "UPDATE extracted_fields
         SET review_state = ?3,
             user_override_value = COALESCE(?4, user_override_value),
             reviewed_at_ms = ?5
         WHERE doc_id = ?1 AND field_id = ?2",
        params![clean_id, field_id, state.as_str(), override_val, now_ms],
    )?;
    if updated == 0 {
        return Err(StorageError::InvalidInput(format!(
            "field {field_id} not found on document {clean_id}"
        )));
    }
    if let Some(value) = &override_val {
        normalize_edited_field(&tx, field_id, value)?;
    }

    let remaining_hazards: i64 = tx.query_row(
        "SELECT count(*) FROM extracted_fields
         WHERE doc_id = ?1 AND status = 'NEEDS_REVIEW' AND review_state = 'machine'",
        params![clean_id],
        |r| r.get(0),
    )?;
    if remaining_hazards == 0 {
        tx.execute(
            "DELETE FROM document_tags WHERE doc_id = ?1 AND tag = ?2",
            params![clean_id, OCR_REVIEW_NEEDED_TAG],
        )?;
    }

    tx.execute(
        "UPDATE documents SET updated_at_ms = ?2 WHERE doc_id = ?1",
        params![clean_id, now_ms],
    )?;
    reindex_document(&tx, doc_rowid)?;
    tx.commit()?;

    get_document_detail(conn, clean_id)?.ok_or_else(|| {
        StorageError::InvalidInput(format!("document missing after review: {clean_id}"))
    })
}

/// Persists a freshly rendered WebP page preview into encrypted CAS and links `document_pages`.
pub fn store_page_preview_webp(
    conn: &mut Connection,
    cas: &CasStore,
    k_cas: &[u8; 32],
    doc_id: &str,
    page_num: u32,
    webp_bytes: &[u8],
    now_ms: i64,
) -> Result<String, StorageError> {
    let clean_id = doc_id.trim();
    if page_num == 0 {
        return Err(StorageError::InvalidInput(
            "page_num must be >= 1".to_owned(),
        ));
    }
    let commit = cas.commit_bytes(
        conn,
        k_cas,
        ArtifactKind::PagePreviewWebp,
        webp_bytes,
        now_ms,
    )?;
    let new_sha = commit.sha256.to_hex();

    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let old_sha: Option<Option<String>> = tx
        .query_row(
            "SELECT preview_sha256 FROM document_pages WHERE doc_id = ?1 AND page_num = ?2",
            params![clean_id, i64::from(page_num)],
            |r| r.get(0),
        )
        .optional()?;
    let Some(prev_opt) = old_sha else {
        return Err(StorageError::InvalidInput(format!(
            "page {page_num} not found on document {clean_id}"
        )));
    };
    if prev_opt.as_deref() == Some(new_sha.as_str()) {
        tx.commit()?;
        return Ok(new_sha);
    }

    tx.execute(
        "UPDATE document_pages SET preview_sha256 = ?3 WHERE doc_id = ?1 AND page_num = ?2",
        params![clean_id, i64::from(page_num), &new_sha],
    )?;
    tx.execute(
        "UPDATE cas_blobs SET state = 'COMMITTED', ref_count = ref_count + 1, updated_at_ms = ?2
         WHERE sha256 = ?1",
        params![&new_sha, now_ms],
    )?;
    if let Some(old) = prev_opt {
        tx.execute(
            "UPDATE cas_blobs
             SET ref_count = MAX(0, ref_count - 1),
                 state = CASE WHEN ref_count <= 1 THEN 'TOMBSTONE' ELSE state END,
                 updated_at_ms = ?2
             WHERE sha256 = ?1",
            params![old, now_ms],
        )?;
    }
    tx.commit()?;
    Ok(new_sha)
}

/// Atomically deletes a document, removes FTS5 entries, merges/optimizes contentless-delete
/// FTS5 tombstones, decrements/tombstones CAS blobs, runs `gc_sweep`, and truncates WAL.
pub fn delete_document(
    conn: &mut Connection,
    cas: &CasStore,
    doc_id: &str,
    now_ms: i64,
) -> Result<DeleteDocumentOutcome, StorageError> {
    let clean_id = doc_id.trim();
    let mut tombstoned_blobs = 0usize;

    let deleted = {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let Some((doc_rowid, pdf_sha)): Option<(i64, String)> = tx
            .query_row(
                "SELECT doc_rowid, pdf_sha256 FROM documents WHERE doc_id = ?1",
                params![clean_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
        else {
            return Ok(DeleteDocumentOutcome::default());
        };

        let mut blob_shas = vec![pdf_sha];
        {
            let mut stmt = tx.prepare(
                "SELECT preview_sha256, ocr_json_sha256 FROM document_pages WHERE doc_id = ?1",
            )?;
            let rows = stmt.query_map(params![clean_id], |r| {
                Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (prev, ocr) = row?;
                if let Some(p) = prev {
                    blob_shas.push(p);
                }
                blob_shas.push(ocr);
            }
        }

        tx.execute(
            "DELETE FROM fts_documents WHERE rowid = ?1",
            params![doc_rowid],
        )?;
        tx.execute(
            "DELETE FROM fts_titles_trigram WHERE rowid = ?1",
            params![doc_rowid],
        )?;
        tx.execute("DELETE FROM documents WHERE doc_id = ?1", params![clean_id])?;

        for sha in &blob_shas {
            tx.execute(
                "UPDATE cas_blobs
                 SET ref_count = MAX(0, ref_count - 1),
                     state = CASE WHEN ref_count <= 1 THEN 'TOMBSTONE' ELSE state END,
                     updated_at_ms = ?2
                 WHERE sha256 = ?1",
                params![sha, now_ms],
            )?;
            let is_tombstone: i64 = tx
                .query_row(
                    "SELECT CASE WHEN state = 'TOMBSTONE' AND ref_count = 0 THEN 1 ELSE 0 END
                     FROM cas_blobs WHERE sha256 = ?1",
                    params![sha],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0);
            if is_tombstone != 0 {
                tombstoned_blobs += 1;
            }
        }

        tx.execute(
            "INSERT INTO fts_documents(fts_documents) VALUES('optimize')",
            [],
        )?;
        tx.execute(
            "INSERT INTO fts_titles_trigram(fts_titles_trigram) VALUES('optimize')",
            [],
        )?;
        tx.commit()?;
        true
    };

    let sweep = cas.gc_sweep(conn)?;
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;

    Ok(DeleteDocumentOutcome {
        deleted,
        tombstoned_blobs,
        reclaimed_bytes: sweep.reclaimed_bytes,
    })
}
