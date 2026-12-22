// SPDX-License-Identifier: MPL-2.0

//! Consolidated atomic `v2 -> v3` vault SQLCipher migration preserving every document, page,
//! extracted field, barcode, and FTS5 index row cleanly under foreign-key verification.

use rusqlite::{Connection, params};

use crate::db::StorageError;

fn extract_v2_tags(conn: &Connection) -> Result<Vec<(String, String)>, StorageError> {
    let mut stmt = conn.prepare("SELECT doc_id, tags_flat FROM documents")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut pairs = Vec::new();
    for row in rows {
        let (doc_id, tags_flat) = row?;
        for raw_tag in tags_flat.split_whitespace() {
            let trimmed = raw_tag.trim();
            if !trimmed.is_empty() {
                pairs.push((doc_id.clone(), trimmed.to_owned()));
            }
        }
    }
    Ok(pairs)
}

fn rebuild_v3_tables_sql() -> &'static str {
    "CREATE TABLE document_tags (
        doc_id TEXT NOT NULL REFERENCES documents(doc_id) ON DELETE CASCADE,
        tag    TEXT NOT NULL,
        PRIMARY KEY (doc_id, tag)
    ) STRICT;
    CREATE INDEX idx_document_tags_tag ON document_tags(tag, doc_id);

    CREATE TABLE documents_v3 (
        doc_rowid           INTEGER PRIMARY KEY,
        doc_id              TEXT NOT NULL UNIQUE,
        batch_uuid          TEXT UNIQUE,
        title               TEXT NOT NULL,
        slug                TEXT NOT NULL,
        doc_date            TEXT NOT NULL,
        correspondent_name  TEXT,
        doc_type_name       TEXT,
        asn                 INTEGER UNIQUE,
        page_count          INTEGER NOT NULL CHECK (page_count >= 1),
        pdf_sha256          TEXT NOT NULL REFERENCES cas_blobs(sha256),
        local_pdf_resident  INTEGER NOT NULL DEFAULT 1,
        origin              TEXT NOT NULL DEFAULT 'scan'
                            CHECK (origin IN ('scan', 'import_pdf', 'import_image')),
        has_embedded_af     INTEGER NOT NULL DEFAULT 0 CHECK (has_embedded_af IN (0, 1)),
        has_digital_sig     INTEGER NOT NULL DEFAULT 0 CHECK (has_digital_sig IN (0, 1)),
        sync_filename_stem  TEXT,
        created_at_ms       INTEGER NOT NULL,
        updated_at_ms       INTEGER NOT NULL
    ) STRICT;

    INSERT INTO documents_v3 (
        doc_rowid, doc_id, batch_uuid, title, slug, doc_date,
        correspondent_name, doc_type_name, asn, page_count, pdf_sha256,
        local_pdf_resident, origin, has_embedded_af, has_digital_sig,
        sync_filename_stem, created_at_ms, updated_at_ms
    )
    SELECT
        doc_rowid, doc_id, batch_uuid, title, slug, doc_date,
        correspondent_name, doc_type_name, asn, page_count, pdf_sha256,
        local_pdf_resident, 'scan', 0, 0,
        doc_date || '_' || slug, created_at_ms, updated_at_ms
    FROM documents;

    DROP TABLE documents;
    ALTER TABLE documents_v3 RENAME TO documents;
    CREATE INDEX idx_documents_date ON documents(doc_date DESC, doc_rowid DESC);
    CREATE INDEX idx_documents_correspondent ON documents(correspondent_name, doc_date DESC);
    CREATE UNIQUE INDEX idx_documents_batch_uuid ON documents(batch_uuid) WHERE batch_uuid IS NOT NULL;

    CREATE TABLE document_pages_v3 (
        doc_id              TEXT NOT NULL REFERENCES documents(doc_id) ON DELETE CASCADE,
        page_num            INTEGER NOT NULL CHECK (page_num >= 1),
        preview_sha256      TEXT REFERENCES cas_blobs(sha256),
        ocr_json_sha256     TEXT NOT NULL REFERENCES cas_blobs(sha256),
        ocr_plain_text      TEXT NOT NULL,
        PRIMARY KEY (doc_id, page_num)
    ) STRICT;

    INSERT INTO document_pages_v3 (doc_id, page_num, preview_sha256, ocr_json_sha256, ocr_plain_text)
    SELECT doc_id, page_num, preview_sha256, ocr_json_sha256, ocr_plain_text
    FROM document_pages;

    DROP TABLE document_pages;
    ALTER TABLE document_pages_v3 RENAME TO document_pages;

    ALTER TABLE extracted_fields ADD COLUMN status TEXT NOT NULL DEFAULT 'VERIFIED'
        CHECK (status IN ('VERIFIED', 'CANDIDATE_PREFILL', 'NEEDS_REVIEW'));
    ALTER TABLE extracted_fields ADD COLUMN review_state TEXT NOT NULL DEFAULT 'machine'
        CHECK (review_state IN ('machine', 'user_confirmed', 'user_edited', 'user_dismissed'));
    ALTER TABLE extracted_fields ADD COLUMN user_override_value TEXT;
    ALTER TABLE extracted_fields ADD COLUMN reviewed_at_ms INTEGER;

    UPDATE extracted_fields
    SET status = CASE
        WHEN validator_passed IN ('NEEDS_REVIEW', 'NeedsReview')
             OR validator_passed LIKE '%NEEDS_REVIEW%'
             OR validator_passed LIKE '%FAILED%'
             OR validator_passed LIKE '%AMBIGUOUS%'
            THEN 'NEEDS_REVIEW'
        WHEN validator_passed LIKE '%PREFILL%'
            THEN 'CANDIDATE_PREFILL'
        ELSE 'VERIFIED'
    END;

    CREATE INDEX idx_fields_doc_status ON extracted_fields(doc_id, status, review_state);
    ALTER TABLE document_barcodes ADD COLUMN raw_bytes BLOB;"
}

/// Upgrades a `user_version = 2` SQLCipher vault database to `user_version = 3` in place.
///
/// Disables foreign keys across the `documents`/`document_pages` table rebuild (SQLite requirement
/// so `DROP TABLE` does not cascade-delete child rows), runs atomically inside `BEGIN IMMEDIATE`,
/// re-enables foreign keys, and verifies `PRAGMA foreign_key_check` is empty.
pub(crate) fn migrate_v2_to_v3(conn: &Connection) -> Result<(), StorageError> {
    let tag_pairs = extract_v2_tags(conn)?;
    conn.execute_batch("PRAGMA foreign_keys = OFF;")?;

    let migration_res: Result<(), StorageError> = (|| {
        conn.execute_batch("BEGIN IMMEDIATE;")?;
        conn.execute_batch(rebuild_v3_tables_sql())?;
        for (doc_id, tag) in &tag_pairs {
            conn.execute(
                "INSERT OR IGNORE INTO document_tags (doc_id, tag) VALUES (?1, ?2)",
                params![doc_id, tag],
            )?;
        }
        conn.execute_batch("PRAGMA user_version = 3; COMMIT;")?;
        Ok(())
    })();

    if let Err(err) = migration_res {
        conn.execute_batch("ROLLBACK; PRAGMA foreign_keys = ON;")
            .ok();
        return Err(err);
    }

    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    let fk_violations: i64 = {
        let mut stmt = conn.prepare("PRAGMA foreign_key_check")?;
        stmt.query_map([], |_| Ok(1i64))?
            .collect::<Result<Vec<_>, _>>()?
            .len() as i64
    };
    if fk_violations != 0 {
        return Err(StorageError::InvalidInput(format!(
            "v2->v3 migration failed foreign_key_check ({fk_violations} violations)"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::db::{VAULT_SCHEMA_VERSION, open_sqlcipher_connection, open_vault_db};
    use crate::search::hybrid_search_rrf;

    fn seed_v2_fixture_db(db_path: &std::path::Path, k_db: &[u8; 32]) {
        let conn = open_sqlcipher_connection(db_path, k_db).unwrap();
        let sha_pdf = "a".repeat(64);
        let sha_prev = "b".repeat(64);
        let sha_ocr = "c".repeat(64);
        conn.execute_batch(&format!(
            "BEGIN IMMEDIATE;
            CREATE TABLE cas_blobs (
                sha256 TEXT PRIMARY KEY CHECK (length(sha256) = 64),
                artifact_kind TEXT NOT NULL,
                plaintext_bytes INTEGER NOT NULL CHECK (plaintext_bytes >= 0),
                cipher_bytes INTEGER NOT NULL CHECK (cipher_bytes >= 0),
                ref_count INTEGER NOT NULL DEFAULT 0 CHECK (ref_count >= 0),
                state TEXT NOT NULL CHECK (state IN ('STAGED', 'COMMITTED', 'EVICTED', 'TOMBSTONE')),
                created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL
            ) STRICT;
            CREATE TABLE documents (
                doc_rowid INTEGER PRIMARY KEY,
                doc_id TEXT NOT NULL UNIQUE,
                batch_uuid TEXT UNIQUE,
                title TEXT NOT NULL,
                slug TEXT NOT NULL,
                doc_date TEXT NOT NULL,
                correspondent_name TEXT,
                doc_type_name TEXT,
                tags_flat TEXT NOT NULL DEFAULT '',
                asn INTEGER UNIQUE,
                page_count INTEGER NOT NULL CHECK (page_count >= 1),
                pdf_sha256 TEXT NOT NULL REFERENCES cas_blobs(sha256),
                sidecar_sha256 TEXT REFERENCES cas_blobs(sha256),
                local_pdf_resident INTEGER NOT NULL DEFAULT 1,
                created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL
            ) STRICT;
            CREATE TABLE document_pages (
                doc_id TEXT NOT NULL REFERENCES documents(doc_id) ON DELETE CASCADE,
                page_num INTEGER NOT NULL CHECK (page_num >= 1),
                preview_sha256 TEXT NOT NULL REFERENCES cas_blobs(sha256),
                ocr_json_sha256 TEXT NOT NULL REFERENCES cas_blobs(sha256),
                ocr_plain_text TEXT NOT NULL,
                PRIMARY KEY (doc_id, page_num)
            ) STRICT;
            CREATE VIRTUAL TABLE fts_documents USING fts5(
                title, taxonomy_meta, extracted_kv_text, ocr_body,
                content='', contentless_delete=1,
                tokenize = \"unicode61 remove_diacritics 2 tokenchars '-_./#@'\"
            );
            CREATE VIRTUAL TABLE fts_titles_trigram USING fts5(
                title_and_vendor, content='', contentless_delete=1,
                tokenize = \"trigram case_sensitive 0\"
            );
            CREATE TABLE extracted_fields (
                field_id INTEGER PRIMARY KEY,
                doc_id TEXT NOT NULL REFERENCES documents(doc_id) ON DELETE CASCADE,
                field_kind TEXT NOT NULL,
                currency_code TEXT,
                amount_minor_units INTEGER,
                decimal_scale INTEGER,
                norm_date TEXT,
                norm_code TEXT,
                page_num INTEGER NOT NULL,
                ocr_token_start INTEGER NOT NULL,
                ocr_token_end INTEGER NOT NULL,
                verbatim_ocr_span TEXT NOT NULL,
                validator_passed TEXT NOT NULL
            ) STRICT;
            CREATE TABLE document_barcodes (
                barcode_id INTEGER PRIMARY KEY,
                doc_id TEXT NOT NULL REFERENCES documents(doc_id) ON DELETE CASCADE,
                page_num INTEGER NOT NULL,
                symbology TEXT NOT NULL,
                raw_payload TEXT NOT NULL,
                norm_payload TEXT NOT NULL,
                has_mandatory_checksum INTEGER NOT NULL CHECK (has_mandatory_checksum IN (0, 1)),
                parity_verified INTEGER NOT NULL CHECK (parity_verified IN (0, 1))
            ) STRICT;
            INSERT INTO cas_blobs VALUES ('{sha_pdf}', 'archival_pdf', 100, 128, 1, 'COMMITTED', 1, 1);
            INSERT INTO cas_blobs VALUES ('{sha_prev}', 'page_preview_webp', 20, 48, 1, 'COMMITTED', 1, 1);
            INSERT INTO cas_blobs VALUES ('{sha_ocr}', 'ocr_tokens_json', 10, 38, 1, 'COMMITTED', 1, 1);
            INSERT INTO documents VALUES (
                1, '01JV2DOC000000000000000001', 'b-v2', 'Legacy Cafe Receipt',
                'legacy-cafe-receipt', '2026-11-20', 'Cafe Rio', 'Receipt',
                'macrodoc:ocr-review-needed receipts', NULL, 1, '{sha_pdf}', NULL, 1, 100, 100
            );
            INSERT INTO document_pages VALUES ('01JV2DOC000000000000000001', 1, '{sha_prev}', '{sha_ocr}', 'Coffee 12.50');
            INSERT INTO fts_documents(rowid, title, taxonomy_meta, extracted_kv_text, ocr_body)
                VALUES (1, 'Legacy Cafe Receipt', 'Cafe Rio Receipt receipts', 'total_amount: 12.50', 'Coffee 12.50');
            INSERT INTO fts_titles_trigram(rowid, title_and_vendor) VALUES (1, 'Legacy Cafe Receipt Cafe Rio');
            INSERT INTO extracted_fields VALUES (
                1, '01JV2DOC000000000000000001', 'total_amount', 'EUR', 1250, 2, NULL, NULL,
                1, 0, 0, '12.50', 'SUM_LINES_EQUALS_TOTAL'
            );
            INSERT INTO extracted_fields VALUES (
                2, '01JV2DOC000000000000000001', 'invoice_date', NULL, NULL, NULL, '2026-11-20', NULL,
                1, 1, 1, '20.11.2026', 'UNVERIFIED_KEYWORD_PREFILL'
            );
            INSERT INTO extracted_fields VALUES (
                3, '01JV2DOC000000000000000001', 'glare_hazard', NULL, NULL, NULL, NULL, NULL,
                1, -1, -1, '', 'GLARE_OCCLUDED_OVERRIDE_NEEDS_REVIEW'
            );
            INSERT INTO document_barcodes VALUES (
                1, '01JV2DOC000000000000000001', 1, 'EAN_13', '4006381333931', '4006381333931', 1, 1
            );
            PRAGMA user_version = 2;
            COMMIT;"
        ))
        .unwrap();
    }

    #[test]
    fn migrates_v2_vault_in_place_to_v3_preserving_rows_tags_and_fts() {
        let dir = std::env::temp_dir().join(format!("macrodoc_v2_to_v3_{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let db_path = dir.join("vault/db/macrodoc.sqlite");
        let k_db = [0x61u8; 32];
        seed_v2_fixture_db(&db_path, &k_db);

        // Open with v3 `open_vault_db` -> triggers atomic in-place v2 -> v3 migration.
        let conn = open_vault_db(&db_path, &k_db).unwrap();
        let uv: i32 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(uv, VAULT_SCHEMA_VERSION);

        let mut tags: Vec<String> = conn
            .prepare("SELECT tag FROM document_tags WHERE doc_id = '01JV2DOC000000000000000001' ORDER BY tag")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        tags.sort();
        assert_eq!(tags, vec!["macrodoc:ocr-review-needed", "receipts"]);

        let statuses: Vec<(String, String, String)> = conn
            .prepare(
                "SELECT field_kind, status, review_state FROM extracted_fields ORDER BY field_id",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            statuses,
            vec![
                ("total_amount".into(), "VERIFIED".into(), "machine".into()),
                (
                    "invoice_date".into(),
                    "CANDIDATE_PREFILL".into(),
                    "machine".into()
                ),
                (
                    "glare_hazard".into(),
                    "NEEDS_REVIEW".into(),
                    "machine".into()
                ),
            ]
        );

        let (origin, stem): (String, String) = conn
            .query_row(
                "SELECT origin, sync_filename_stem FROM documents WHERE doc_id = '01JV2DOC000000000000000001'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(origin, "scan");
        assert_eq!(stem, "2026-11-20_legacy-cafe-receipt");

        let hits = hybrid_search_rrf(&conn, "Legacy Cafe", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].doc_id, "01JV2DOC000000000000000001");

        std::fs::remove_dir_all(&dir).ok();
    }
}
