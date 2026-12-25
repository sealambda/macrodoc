// SPDX-License-Identifier: MPL-2.0

//! Hybrid Reciprocal Rank Fusion (`RRF`) search combining four-column contentless-delete
//! `FTS5` (`bm25(fts_documents, 10.0, 5.0, 4.0, 1.0)`) and `fts_titles_trigram`
//! (`FTS5` + trigram `RRF`).

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::db::StorageError;

const RRF_K: f64 = 60.0;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub doc_rowid: i64,
    pub doc_id: String,
    pub title: String,
    pub doc_date: String,
    pub local_pdf_resident: bool,
    pub fts_rank: Option<usize>,
    pub rrf_score: f64,
}

/// Sanitizes a user query string into quoted FTS5 tokens joined by `AND` so punctuation
/// or operators never trigger SQLite FTS5 syntax errors.
pub fn build_safe_fts5_match_query(raw_query: &str) -> Option<String> {
    let tokens: Vec<String> = raw_query
        .split_whitespace()
        .map(|t| t.trim_matches(|c: char| !c.is_alphanumeric() && !"-_./#@".contains(c)))
        .filter(|t| !t.is_empty())
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" "))
    }
}

/// Executes hybrid lexical (`fts_documents` + `fts_titles_trigram`) search fused via RRF
/// `score(d) = 1/(60 + r_fts(d)) + 1/(60 + r_tri(d))`. A blank query lists the newest documents.
pub fn hybrid_search_rrf(
    conn: &Connection,
    query_text: &str,
    limit: usize,
) -> Result<Vec<SearchHit>, StorageError> {
    let candidate_k = (limit.max(1) * 2).clamp(20, 100);
    let mut fts_ranks: HashMap<i64, usize> = HashMap::new();
    let mut tri_ranks: HashMap<i64, usize> = HashMap::new();

    if let Some(fts_expr) = build_safe_fts5_match_query(query_text) {
        let mut stmt = conn.prepare_cached(
            "SELECT rowid, bm25(fts_documents, 10.0, 5.0, 4.0, 1.0) AS score
             FROM fts_documents
             WHERE fts_documents MATCH ?1
             ORDER BY score ASC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![fts_expr, candidate_k as i64], |r| {
            r.get::<_, i64>(0)
        })?;
        for (idx, rowid_res) in rows.enumerate() {
            let rowid = rowid_res?;
            fts_ranks.entry(rowid).or_insert(idx + 1);
        }

        // Supplement with trigram title/vendor matches when query has >= 3 chars.
        let trimmed = query_text.trim();
        if trimmed.chars().count() >= 3 {
            let trigram_expr = format!("\"{}\"", trimmed.replace('"', "\"\""));
            let mut tri_stmt = conn.prepare_cached(
                "SELECT rowid FROM fts_titles_trigram
                 WHERE fts_titles_trigram MATCH ?1
                 ORDER BY bm25(fts_titles_trigram) ASC
                 LIMIT ?2",
            )?;
            let tri_rows = tri_stmt.query_map(params![trigram_expr, candidate_k as i64], |r| {
                r.get::<_, i64>(0)
            })?;
            for (idx, rowid_res) in tri_rows.enumerate() {
                let rowid = rowid_res?;
                tri_ranks.entry(rowid).or_insert(idx + 1);
            }
        }
    }

    if query_text.trim().is_empty() {
        let mut stmt = conn
            .prepare_cached("SELECT doc_rowid FROM documents ORDER BY doc_rowid DESC LIMIT ?1")?;
        let rows = stmt.query_map(params![limit as i64], |r| r.get::<_, i64>(0))?;
        for (idx, rowid_res) in rows.enumerate() {
            fts_ranks.insert(rowid_res?, idx + 1);
        }
    }

    let mut all_rowids: Vec<i64> = fts_ranks.keys().chain(tri_ranks.keys()).copied().collect();
    all_rowids.sort_unstable();
    all_rowids.dedup();

    let mut scored: Vec<(i64, Option<usize>, f64)> = all_rowids
        .into_iter()
        .map(|rowid| {
            let r_fts = fts_ranks.get(&rowid).copied();
            let r_tri = tri_ranks.get(&rowid).copied();
            let s_fts = r_fts.map_or(0.0, |r| 1.0 / (RRF_K + r as f64));
            let s_tri = r_tri.map_or(0.0, |r| 1.0 / (RRF_K + r as f64));
            (rowid, r_fts.or(r_tri), s_fts + s_tri)
        })
        .collect();

    scored.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    scored.truncate(limit);

    let mut hits = Vec::with_capacity(scored.len());
    let mut meta_stmt = conn.prepare_cached(
        "SELECT doc_id, title, doc_date, local_pdf_resident FROM documents WHERE doc_rowid = ?1",
    )?;
    for (rowid, fts_rank, rrf_score) in scored {
        if let Some((doc_id, title, doc_date, resident)) = meta_stmt
            .query_row(params![rowid], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)? != 0,
                ))
            })
            .optional()?
        {
            hits.push(SearchHit {
                doc_rowid: rowid,
                doc_id,
                title,
                doc_date,
                local_pdf_resident: resident,
                fts_rank,
                rrf_score,
            });
        }
    }
    Ok(hits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cas::{ArtifactKind, CasStore};
    use crate::db::{NewDocumentRecord, NewPageRecord, insert_document_aligned, open_vault_db};
    use std::time::Instant;

    #[test]
    fn bm25_four_column_weights_and_zero_shadow_content_table() {
        let dir = std::env::temp_dir().join(format!("macrodoc_fts_weights_{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let cas = CasStore::new(&dir).unwrap();
        let mut conn = open_vault_db(&dir.join("db/macrodoc.sqlite"), &[0x44u8; 32]).unwrap();
        let k_cas = [0x55u8; 32];

        let pdf = cas
            .commit_bytes(&mut conn, &k_cas, ArtifactKind::ArchivalPdf, b"%PDF", 100)
            .unwrap();
        let prev = cas
            .commit_bytes(
                &mut conn,
                &k_cas,
                ArtifactKind::PagePreviewWebp,
                b"RIFF",
                100,
            )
            .unwrap();
        let ocr = cas
            .commit_bytes(&mut conn, &k_cas, ArtifactKind::OcrTokensJson, b"{}", 100)
            .unwrap();

        // Doc A: needle in ocr_body (weight 1.0)
        // Doc B: needle in extracted_kv_text (weight 4.0)
        // Doc C: needle in taxonomy_meta (weight 5.0)
        // Doc D: needle in title (weight 10.0)
        let specs = [
            (
                "01JDOCA0000000000000000001",
                "Generic Note",
                "misc",
                "kv",
                "needle invoice body",
            ),
            (
                "01JDOCB0000000000000000002",
                "Generic Note",
                "misc",
                "needle",
                "body",
            ),
            (
                "01JDOCC0000000000000000003",
                "Generic Note",
                "needle",
                "kv",
                "body",
            ),
            (
                "01JDOCD0000000000000000004",
                "needle Title",
                "misc",
                "kv",
                "body",
            ),
        ];

        for (i, (id, title, tax, kv, body)) in specs.into_iter().enumerate() {
            insert_document_aligned(
                &mut conn,
                &NewDocumentRecord {
                    doc_id: id.to_owned(),
                    batch_uuid: None,
                    title: title.to_owned(),
                    slug: format!("doc-{i}"),
                    doc_date: "2026-12-11".to_owned(),
                    correspondent_name: Some(tax.to_owned()),
                    doc_type_name: None,
                    tags_flat: String::new(),
                    asn: None,
                    pdf_sha256: pdf.sha256.to_hex(),
                    sidecar_sha256: None,
                    extracted_kv_text: kv.to_owned(),
                    pages: vec![NewPageRecord {
                        page_num: 1,
                        preview_sha256: prev.sha256.to_hex(),
                        ocr_json_sha256: ocr.sha256.to_hex(),
                        ocr_plain_text: body.to_owned(),
                    }],
                    fields: vec![],
                    barcodes: vec![],
                    now_ms: 1000 + i as i64,
                },
            )
            .unwrap();
        }

        // Verify 0 B `fts_documents_content` shadow table!
        let shadow_exists: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name = 'fts_documents_content'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            shadow_exists, 0,
            "content='' FTS5 must have zero shadow content table"
        );

        let hits = hybrid_search_rrf(&conn, "needle", 10).unwrap();
        let ids: Vec<&str> = hits.iter().map(|h| h.doc_id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "01JDOCD0000000000000000004", // title (10.0)
                "01JDOCC0000000000000000003", // taxonomy_meta (5.0)
                "01JDOCB0000000000000000002", // extracted_kv_text (4.0)
                "01JDOCA0000000000000000001", // ocr_body (1.0)
            ]
        );

        let newest = hybrid_search_rrf(&conn, " ", 2).unwrap();
        let ids: Vec<&str> = newest.iter().map(|h| h.doc_id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["01JDOCD0000000000000000004", "01JDOCC0000000000000000003"]
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn benchmark_50k_documents_rrf_latency_and_zero_shadow_content() {
        let dir = std::env::temp_dir().join(format!("macrodoc_bench_50k_{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let cas = CasStore::new(&dir).unwrap();
        let mut conn = open_vault_db(&dir.join("db/macrodoc.sqlite"), &[0x21u8; 32]).unwrap();
        let k_cas = [0x33u8; 32];

        let pdf = cas
            .commit_bytes(&mut conn, &k_cas, ArtifactKind::ArchivalPdf, b"%PDF", 100)
            .unwrap();
        let prev = cas
            .commit_bytes(
                &mut conn,
                &k_cas,
                ArtifactKind::PagePreviewWebp,
                b"RIFF",
                100,
            )
            .unwrap();
        let ocr = cas
            .commit_bytes(&mut conn, &k_cas, ArtifactKind::OcrTokensJson, b"{}", 100)
            .unwrap();
        let pdf_hex = pdf.sha256.to_hex();
        let prev_hex = prev.sha256.to_hex();
        let ocr_hex = ocr.sha256.to_hex();

        let n_docs = 50_000usize;
        {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .unwrap();
            let mut stmt_doc = tx
                .prepare(
                    "INSERT INTO documents (
                        doc_id, title, slug, doc_date, correspondent_name, doc_type_name,
                        tags_flat, asn, page_count, pdf_sha256, sidecar_sha256,
                        local_pdf_resident, created_at_ms, updated_at_ms
                    ) VALUES (?1, ?2, ?3, '2026-12-11', ?4, 'Invoice', 'tax', NULL, 1, ?5, NULL, 1, 100, 100)",
                )
                .unwrap();
            let mut stmt_page = tx
                .prepare(
                    "INSERT INTO document_pages (doc_id, page_num, preview_sha256, ocr_json_sha256, ocr_plain_text)
                     VALUES (?1, 1, ?2, ?3, ?4)",
                )
                .unwrap();
            let mut stmt_fts = tx
                .prepare(
                    "INSERT INTO fts_documents(rowid, title, taxonomy_meta, extracted_kv_text, ocr_body)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )
                .unwrap();
            let mut stmt_tri = tx
                .prepare("INSERT INTO fts_titles_trigram(rowid, title_and_vendor) VALUES (?1, ?2)")
                .unwrap();

            for i in 0..n_docs {
                let doc_id = format!("01J50K{:020}", i);
                let title = if i % 500 == 0 {
                    format!("Oncology Lab Statement #{i}")
                } else {
                    format!("Utility Invoice #{i}")
                };
                let vendor = format!("Vendor{}", i % 100);
                let body = format!("Total $143.50 reference DOC-{i} oncology clinic payment");
                stmt_doc
                    .execute(params![doc_id, title, format!("slug-{i}"), vendor, pdf_hex])
                    .unwrap();
                let rowid = tx.last_insert_rowid();
                stmt_page
                    .execute(params![doc_id, prev_hex, ocr_hex, body])
                    .unwrap();
                stmt_fts
                    .execute(params![rowid, title, vendor, "143.50", body])
                    .unwrap();
                stmt_tri
                    .execute(params![rowid, format!("{title} {vendor}")])
                    .unwrap();
            }
            drop(stmt_tri);
            drop(stmt_fts);
            drop(stmt_page);
            drop(stmt_doc);
            tx.commit().unwrap();
        }

        conn.execute_batch(
            "PRAGMA wal_checkpoint(TRUNCATE);
             INSERT INTO fts_documents(fts_documents) VALUES('optimize');",
        )
        .unwrap();

        let shadow_exists: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name = 'fts_documents_content'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(shadow_exists, 0);

        // Warm statement cache, then time 40 FTS5 + trigram RRF queries
        let _ = hybrid_search_rrf(&conn, "Oncology Statement", 20).unwrap();
        let mut fts_us = Vec::with_capacity(40);
        for _ in 0..40 {
            let tf = Instant::now();
            let fts_hits = hybrid_search_rrf(&conn, "Oncology Statement", 20).unwrap();
            fts_us.push(tf.elapsed().as_micros());
            assert!(!fts_hits.is_empty());
        }
        fts_us.sort_unstable();
        let fts_p99 = fts_us[((fts_us.len() * 99) / 100).min(fts_us.len() - 1)];
        eprintln!("50k FTS+trigram RRF p99={fts_p99} us");
        #[cfg(not(debug_assertions))]
        {
            assert!(
                fts_p99 < 10_000,
                "50k FTS5 p99 exceeded 10 ms: fts={fts_p99} us"
            );
        }
        let _ = fts_p99;

        std::fs::remove_dir_all(&dir).ok();
    }
}
