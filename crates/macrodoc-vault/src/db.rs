// SPDX-License-Identifier: MPL-2.0

//! `SQLCipher 4.6+` (`kdf_iter = 1` `< 3 ms` open), custom `aws-lc-rs` provider linkage,
//! `§5.1` `STRICT` schema with `doc_rowid`-aligned `FTS5`, and `image-webp`
//! preview codec (`SQLCipher` + `FTS5`).

use std::io::Cursor;
use std::path::Path;

use image_webp::{ColorType, EncoderParams, WebPDecoder, WebPEncoder};
use macrodoc_imaging::ExtractionStatus;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use zeroize::Zeroizing;

use crate::db_migrate::migrate_v2_to_v3;
use crate::sqlcipher_provider::ensure_custom_provider_linked;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("SQLite/SQLCipher error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("MDOCSTR2 stream error: {0}")]
    Stream(#[from] crate::StreamError),
    #[error("WebP codec error: {0}")]
    Webp(String),
    #[error("CAS blob {0} missing or not in COMMITTED state")]
    BlobNotResident(String),
    #[error("injected fault at CAS commit step {0:?}")]
    InjectedFault(crate::cas::CasCommitStep),
    #[error("invalid document or embedding dimension: {0}")]
    InvalidInput(String),
    #[error("unsupported vault schema user_version: {0}")]
    UnsupportedSchemaVersion(i32),
}

pub const VAULT_SCHEMA_VERSION: i32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentOrigin {
    Scan,
    ImportPdf,
    ImportImage,
}

impl DocumentOrigin {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Scan => "scan",
            Self::ImportPdf => "import_pdf",
            Self::ImportImage => "import_image",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw {
            "import_pdf" => Self::ImportPdf,
            "import_image" => Self::ImportImage,
            _ => Self::Scan,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldReviewState {
    Machine,
    UserConfirmed,
    UserEdited,
    UserDismissed,
}

impl FieldReviewState {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Machine => "machine",
            Self::UserConfirmed => "user_confirmed",
            Self::UserEdited => "user_edited",
            Self::UserDismissed => "user_dismissed",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw {
            "user_confirmed" => Self::UserConfirmed,
            "user_edited" => Self::UserEdited,
            "user_dismissed" => Self::UserDismissed,
            _ => Self::Machine,
        }
    }
}

/// Guarantees our non-OpenSSL `aws-lc-rs` SQLCipher provider is linked on non-Apple targets.
pub fn ensure_sqlite_extensions_registered() {
    ensure_custom_provider_linked();
}

/// Formats a 32-byte key into SQLCipher's raw 256-bit hex key pragma (`x'<64_hex>'`).
pub fn format_sqlcipher_raw_key_pragma(key: &[u8; 32]) -> Zeroizing<String> {
    let mut s = Zeroizing::new(String::with_capacity(68));
    s.push_str("x'");
    for b in key {
        use std::fmt::Write;
        write!(&mut *s, "{b:02x}").ok();
    }
    s.push('\'');
    s
}

/// Opens any `SQLCipher` database using fast raw-key pragmas (`< 3 ms` open via `kdf_iter = 1`).
pub fn open_sqlcipher_connection(
    db_path: &Path,
    raw_key_32: &[u8; 32],
) -> Result<Connection, StorageError> {
    ensure_sqlite_extensions_registered();
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let conn = Connection::open(db_path)?;
    let key_pragma = format_sqlcipher_raw_key_pragma(raw_key_32);

    conn.pragma_update(None, "key", key_pragma.as_str())?;
    conn.pragma_update(None, "cipher_page_size", 4096)?;
    conn.pragma_update(None, "kdf_iter", 1)?;
    conn.pragma_update(None, "cipher_memory_security", "ON")?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA wal_autocheckpoint = 1000;
         PRAGMA cache_size = -8000;
         PRAGMA temp_store = MEMORY;
         PRAGMA mmap_size = 0;
         PRAGMA foreign_keys = ON;
         PRAGMA secure_delete = ON;
         PRAGMA busy_timeout = 5000;",
    )?;
    // Verify key unlocks database pages immediately
    let _: i64 = conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0))?;
    Ok(conn)
}

/// Opens `vault/db/macrodoc.sqlite` under `K_db` and ensures schema `user_version = 3`
/// (migrating `v2 -> v3` atomically in place and initializing fresh vaults cleanly).
pub fn open_vault_db(db_path: &Path, k_db: &[u8; 32]) -> Result<Connection, StorageError> {
    let conn = open_sqlcipher_connection(db_path, k_db)?;
    let user_version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if user_version > VAULT_SCHEMA_VERSION {
        return Err(StorageError::UnsupportedSchemaVersion(user_version));
    }
    if user_version == 1 {
        conn.execute_batch(
            "BEGIN IMMEDIATE;
            DROP TABLE IF EXISTS document_barcodes;
            DROP TABLE IF EXISTS extracted_fields;
            DROP TABLE IF EXISTS document_pages;
            DROP TABLE IF EXISTS document_tags;
            DROP TABLE IF EXISTS fts_documents;
            DROP TABLE IF EXISTS fts_titles_trigram;
            DROP TABLE IF EXISTS documents;
            DROP TABLE IF EXISTS cas_blobs;
            PRAGMA user_version = 0;
            COMMIT;",
        )?;
    }
    if user_version == 2 {
        migrate_v2_to_v3(&conn)?;
        return Ok(conn);
    }
    let initialized: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'document_tags'",
        [],
        |r| r.get(0),
    )?;
    if initialized == 0 || user_version != VAULT_SCHEMA_VERSION {
        init_vault_schema(&conn)?;
    }
    Ok(conn)
}

/// Applies the v3 schema (`STRICT` relational tables + `document_tags` + contentless-delete `FTS5`
/// + trigram `FTS5`) inside an atomic transaction and stamps `PRAGMA user_version = 3`.
pub fn init_vault_schema(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch(
        "BEGIN IMMEDIATE;
        CREATE TABLE IF NOT EXISTS cas_blobs (
            sha256          TEXT PRIMARY KEY CHECK (length(sha256) = 64),
            artifact_kind   TEXT NOT NULL,
            plaintext_bytes INTEGER NOT NULL CHECK (plaintext_bytes >= 0),
            cipher_bytes    INTEGER NOT NULL CHECK (cipher_bytes >= 0),
            ref_count       INTEGER NOT NULL DEFAULT 0 CHECK (ref_count >= 0),
            state           TEXT NOT NULL CHECK (state IN ('STAGED', 'COMMITTED', 'EVICTED', 'TOMBSTONE')),
            created_at_ms   INTEGER NOT NULL,
            updated_at_ms   INTEGER NOT NULL
        ) STRICT;

        CREATE TABLE IF NOT EXISTS documents (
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

        CREATE INDEX IF NOT EXISTS idx_documents_date
            ON documents(doc_date DESC, doc_rowid DESC);
        CREATE INDEX IF NOT EXISTS idx_documents_correspondent
            ON documents(correspondent_name, doc_date DESC);
        CREATE UNIQUE INDEX IF NOT EXISTS idx_documents_batch_uuid
            ON documents(batch_uuid) WHERE batch_uuid IS NOT NULL;

        CREATE TABLE IF NOT EXISTS document_tags (
            doc_id TEXT NOT NULL REFERENCES documents(doc_id) ON DELETE CASCADE,
            tag    TEXT NOT NULL,
            PRIMARY KEY (doc_id, tag)
        ) STRICT;

        CREATE INDEX IF NOT EXISTS idx_document_tags_tag
            ON document_tags(tag, doc_id);

        CREATE TABLE IF NOT EXISTS document_pages (
            doc_id              TEXT NOT NULL REFERENCES documents(doc_id) ON DELETE CASCADE,
            page_num            INTEGER NOT NULL CHECK (page_num >= 1),
            preview_sha256      TEXT REFERENCES cas_blobs(sha256),
            ocr_json_sha256     TEXT NOT NULL REFERENCES cas_blobs(sha256),
            ocr_plain_text      TEXT NOT NULL,
            PRIMARY KEY (doc_id, page_num)
        ) STRICT;

        CREATE VIRTUAL TABLE IF NOT EXISTS fts_documents USING fts5(
            title,
            taxonomy_meta,
            extracted_kv_text,
            ocr_body,
            content='',
            contentless_delete=1,
            tokenize = \"unicode61 remove_diacritics 2 tokenchars '-_./#@'\"
        );

        CREATE VIRTUAL TABLE IF NOT EXISTS fts_titles_trigram USING fts5(
            title_and_vendor,
            content='',
            contentless_delete=1,
            tokenize = \"trigram case_sensitive 0\"
        );

        CREATE TABLE IF NOT EXISTS extracted_fields (
            field_id            INTEGER PRIMARY KEY,
            doc_id              TEXT NOT NULL REFERENCES documents(doc_id) ON DELETE CASCADE,
            field_kind          TEXT NOT NULL,
            currency_code       TEXT,
            amount_minor_units  INTEGER,
            decimal_scale       INTEGER,
            norm_date           TEXT,
            norm_code           TEXT,
            page_num            INTEGER NOT NULL,
            ocr_token_start     INTEGER NOT NULL,
            ocr_token_end       INTEGER NOT NULL,
            verbatim_ocr_span   TEXT NOT NULL,
            validator_passed    TEXT NOT NULL,
            status              TEXT NOT NULL DEFAULT 'VERIFIED'
                                CHECK (status IN ('VERIFIED', 'CANDIDATE_PREFILL', 'NEEDS_REVIEW')),
            review_state        TEXT NOT NULL DEFAULT 'machine'
                                CHECK (review_state IN ('machine', 'user_confirmed', 'user_edited', 'user_dismissed')),
            user_override_value TEXT,
            reviewed_at_ms      INTEGER
        ) STRICT;

        CREATE INDEX IF NOT EXISTS idx_fields_currency_amount
            ON extracted_fields(field_kind, currency_code, amount_minor_units);
        CREATE INDEX IF NOT EXISTS idx_fields_date
            ON extracted_fields(field_kind, norm_date);
        CREATE INDEX IF NOT EXISTS idx_fields_norm_code
            ON extracted_fields(norm_code);
        CREATE INDEX IF NOT EXISTS idx_fields_doc_status
            ON extracted_fields(doc_id, status, review_state);

        CREATE TABLE IF NOT EXISTS document_barcodes (
            barcode_id             INTEGER PRIMARY KEY,
            doc_id                 TEXT NOT NULL REFERENCES documents(doc_id) ON DELETE CASCADE,
            page_num               INTEGER NOT NULL,
            symbology              TEXT NOT NULL,
            raw_payload            TEXT NOT NULL,
            norm_payload           TEXT NOT NULL,
            has_mandatory_checksum INTEGER NOT NULL CHECK (has_mandatory_checksum IN (0, 1)),
            parity_verified        INTEGER NOT NULL CHECK (parity_verified IN (0, 1)),
            raw_bytes              BLOB
        ) STRICT;

        CREATE INDEX IF NOT EXISTS idx_barcodes_payload
            ON document_barcodes(norm_payload);
        PRAGMA user_version = 3;
        COMMIT;",
    )?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewPageRecord {
    pub page_num: i64,
    pub preview_sha256: Option<String>,
    pub ocr_json_sha256: String,
    pub ocr_plain_text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewExtractedField {
    pub field_kind: String,
    pub currency_code: Option<String>,
    pub amount_minor_units: Option<i64>,
    pub decimal_scale: Option<i64>,
    pub norm_date: Option<String>,
    pub norm_code: Option<String>,
    pub page_num: i64,
    pub ocr_token_start: i64,
    pub ocr_token_end: i64,
    pub verbatim_ocr_span: String,
    pub validator_passed: String,
    pub status: ExtractionStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewBarcodeRecord {
    pub page_num: i64,
    pub symbology: String,
    pub raw_payload: String,
    pub norm_payload: String,
    pub has_mandatory_checksum: bool,
    pub parity_verified: bool,
    pub raw_bytes: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct NewDocumentRecord {
    pub doc_id: String,
    pub batch_uuid: Option<String>,
    pub title: String,
    pub slug: String,
    pub doc_date: String,
    pub correspondent_name: Option<String>,
    pub doc_type_name: Option<String>,
    pub tags: Vec<String>,
    pub asn: Option<i64>,
    pub pdf_sha256: String,
    pub origin: DocumentOrigin,
    pub has_embedded_af: bool,
    pub has_digital_sig: bool,
    pub sync_filename_stem: Option<String>,
    pub pages: Vec<NewPageRecord>,
    pub fields: Vec<NewExtractedField>,
    pub barcodes: Vec<NewBarcodeRecord>,
    pub now_ms: i64,
}

fn insert_document_children(
    tx: &rusqlite::Transaction<'_>,
    doc: &NewDocumentRecord,
) -> Result<(), StorageError> {
    for tag in &doc.tags {
        let trimmed = tag.trim();
        if !trimmed.is_empty() {
            tx.execute(
                "INSERT OR IGNORE INTO document_tags (doc_id, tag) VALUES (?1, ?2)",
                params![doc.doc_id, trimmed],
            )?;
        }
    }

    for page in &doc.pages {
        tx.execute(
            "INSERT INTO document_pages (doc_id, page_num, preview_sha256, ocr_json_sha256, ocr_plain_text)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                doc.doc_id,
                page.page_num,
                page.preview_sha256,
                page.ocr_json_sha256,
                page.ocr_plain_text,
            ],
        )?;
    }

    for f in &doc.fields {
        tx.execute(
            "INSERT INTO extracted_fields (
                doc_id, field_kind, currency_code, amount_minor_units, decimal_scale,
                norm_date, norm_code, page_num, ocr_token_start, ocr_token_end,
                verbatim_ocr_span, validator_passed, status, review_state
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 'machine')",
            params![
                doc.doc_id,
                f.field_kind,
                f.currency_code,
                f.amount_minor_units,
                f.decimal_scale,
                f.norm_date,
                f.norm_code,
                f.page_num,
                f.ocr_token_start,
                f.ocr_token_end,
                f.verbatim_ocr_span,
                f.validator_passed,
                f.status.as_str(),
            ],
        )?;
    }

    for b in &doc.barcodes {
        tx.execute(
            "INSERT INTO document_barcodes (
                doc_id, page_num, symbology, raw_payload, norm_payload,
                has_mandatory_checksum, parity_verified, raw_bytes
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                doc.doc_id,
                b.page_num,
                b.symbology,
                b.raw_payload,
                b.norm_payload,
                i64::from(b.has_mandatory_checksum),
                i64::from(b.parity_verified),
                b.raw_bytes,
            ],
        )?;
    }
    Ok(())
}

/// Single canonical FTS5 writer: replaces `fts_documents` and `fts_titles_trigram` entries for
/// `doc_rowid` from the authoritative relational rows (`documents`, `document_tags`, `document_pages`,
/// `extracted_fields`, `document_barcodes`).
pub fn reindex_document(
    tx: &rusqlite::Transaction<'_>,
    doc_rowid: i64,
) -> Result<(), StorageError> {
    tx.execute(
        "DELETE FROM fts_documents WHERE rowid = ?1",
        params![doc_rowid],
    )?;
    tx.execute(
        "DELETE FROM fts_titles_trigram WHERE rowid = ?1",
        params![doc_rowid],
    )?;

    let Some((doc_id, title, correspondent, doc_type)): Option<(
        String,
        String,
        Option<String>,
        Option<String>,
    )> = tx
        .query_row(
            "SELECT doc_id, title, correspondent_name, doc_type_name FROM documents WHERE doc_rowid = ?1",
            params![doc_rowid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?
    else {
        return Ok(());
    };

    let tags: Vec<String> = {
        let mut stmt =
            tx.prepare("SELECT tag FROM document_tags WHERE doc_id = ?1 ORDER BY tag ASC")?;
        stmt.query_map(params![&doc_id], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?
    };
    let ocr_body: String = {
        let mut stmt = tx.prepare(
            "SELECT ocr_plain_text FROM document_pages WHERE doc_id = ?1 ORDER BY page_num ASC",
        )?;
        let parts = stmt
            .query_map(params![&doc_id], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        parts.join("\n")
    };

    let mut kv_lines = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT field_kind, verbatim_ocr_span, user_override_value, status, review_state
             FROM extracted_fields WHERE doc_id = ?1 ORDER BY field_id ASC",
        )?;
        let rows = stmt.query_map(params![&doc_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;
        for row in rows {
            let (kind, verbatim, override_val, status, review_state) = row?;
            if review_state == "user_dismissed"
                || (status == "NEEDS_REVIEW" && review_state == "machine")
            {
                continue;
            }
            let effective = override_val.as_deref().unwrap_or(verbatim.as_str()).trim();
            if !effective.is_empty() {
                kv_lines.push(format!("{kind}: {effective}"));
            }
        }
    }
    {
        let mut stmt = tx.prepare(
            "SELECT symbology, raw_payload FROM document_barcodes WHERE doc_id = ?1 ORDER BY barcode_id ASC",
        )?;
        let rows = stmt.query_map(params![&doc_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (sym, payload) = row?;
            if !payload.trim().is_empty() {
                kv_lines.push(format!("barcode({sym}): {}", payload.trim()));
            }
        }
    }

    let taxonomy_meta = format!(
        "{} {} {}",
        correspondent.as_deref().unwrap_or(""),
        doc_type.as_deref().unwrap_or(""),
        tags.join(" ")
    );
    let title_and_vendor = format!("{} {}", title, correspondent.as_deref().unwrap_or(""));

    tx.execute(
        "INSERT INTO fts_documents(rowid, title, taxonomy_meta, extracted_kv_text, ocr_body)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            doc_rowid,
            title,
            taxonomy_meta,
            kv_lines.join("\n"),
            ocr_body
        ],
    )?;
    tx.execute(
        "INSERT INTO fts_titles_trigram(rowid, title_and_vendor) VALUES (?1, ?2)",
        params![doc_rowid, title_and_vendor],
    )?;
    Ok(())
}

/// Inserts a document and synchronizes `documents.doc_rowid` identically across `document_tags`,
/// `fts_documents`, `fts_titles_trigram`, `document_pages`, `extracted_fields`, and `document_barcodes`.
pub fn insert_document_aligned(
    conn: &mut Connection,
    doc: &NewDocumentRecord,
) -> Result<i64, StorageError> {
    if doc.pages.is_empty() {
        return Err(StorageError::InvalidInput(
            "document must have at least one page".into(),
        ));
    }
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

    tx.execute(
        "INSERT INTO documents (
            doc_id, batch_uuid, title, slug, doc_date, correspondent_name, doc_type_name,
            asn, page_count, pdf_sha256, local_pdf_resident,
            origin, has_embedded_af, has_digital_sig, sync_filename_stem,
            created_at_ms, updated_at_ms
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 1, ?11, ?12, ?13, ?14, ?15, ?15)",
        params![
            doc.doc_id,
            doc.batch_uuid,
            doc.title,
            doc.slug,
            doc.doc_date,
            doc.correspondent_name,
            doc.doc_type_name,
            doc.asn,
            doc.pages.len() as i64,
            doc.pdf_sha256,
            doc.origin.as_str(),
            i64::from(doc.has_embedded_af),
            i64::from(doc.has_digital_sig),
            doc.sync_filename_stem,
            doc.now_ms,
        ],
    )?;
    let doc_rowid = tx.last_insert_rowid();
    insert_document_children(&tx, doc)?;
    reindex_document(&tx, doc_rowid)?;

    // Mark referenced CAS blobs COMMITTED and bump ref_counts.
    for sha in std::iter::once(doc.pdf_sha256.as_str())
        .chain(doc.pages.iter().filter_map(|p| p.preview_sha256.as_deref()))
        .chain(doc.pages.iter().map(|p| p.ocr_json_sha256.as_str()))
    {
        tx.execute(
            "UPDATE cas_blobs SET state = 'COMMITTED', ref_count = ref_count + 1, updated_at_ms = ?2
             WHERE sha256 = ?1",
            params![sha, doc.now_ms],
        )?;
    }

    tx.commit()?;
    Ok(doc_rowid)
}

/// Encodes an RGB8 preview image as lossless VP8L WebP via pure-Rust `image-webp`.
pub fn encode_webp_preview_lossless(
    rgb8: &[u8],
    width: u32,
    height: u32,
) -> Result<Vec<u8>, StorageError> {
    if rgb8.len() != (width as usize) * (height as usize) * 3 {
        return Err(StorageError::Webp("RGB8 buffer size mismatch".into()));
    }
    let mut out = Vec::new();
    let mut enc = WebPEncoder::new(&mut out);
    let mut params = EncoderParams::default();
    params.use_lossy = false;
    enc.set_params(params);
    enc.encode(rgb8, width, height, ColorType::Rgb8)
        .map_err(|e| StorageError::Webp(format!("{e}")))?;
    Ok(out)
}

/// Decodes a WebP preview back to `(width, height, raw_bytes, has_alpha)`.
pub fn decode_webp_preview(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>, bool), StorageError> {
    let mut dec =
        WebPDecoder::new(Cursor::new(bytes)).map_err(|e| StorageError::Webp(format!("{e}")))?;
    let (w, h) = dec.dimensions();
    let has_alpha = dec.has_alpha();
    let len = dec
        .output_buffer_size()
        .ok_or_else(|| StorageError::Webp("missing output buffer size".into()))?;
    let mut out = vec![0u8; len];
    dec.read_image(&mut out)
        .map_err(|e| StorageError::Webp(format!("{e}")))?;
    Ok((w, h, out, has_alpha))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn sqlcipher_opens_with_exact_pragmas_and_webp_roundtrip() {
        let dir = std::env::temp_dir().join(format!("macrodoc_db_test_{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let db_path = dir.join("vault/db/macrodoc.sqlite");
        let k_db = [0x3Au8; 32];

        // First open creates schema
        {
            let conn = open_vault_db(&db_path, &k_db).unwrap();
            let fts_exists: i64 = conn
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE name = 'fts_titles_trigram'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(fts_exists, 1);

            let jm: String = conn
                .query_row("PRAGMA journal_mode", [], |r| r.get(0))
                .unwrap();
            assert_eq!(jm.to_ascii_lowercase(), "wal");
            let fk: i64 = conn
                .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
                .unwrap();
            assert_eq!(fk, 1);
            let cs: i64 = conn
                .query_row("PRAGMA cache_size", [], |r| r.get(0))
                .unwrap();
            assert_eq!(cs, -8000);
            let ps: String = conn
                .query_row("PRAGMA cipher_page_size", [], |r| r.get(0))
                .unwrap();
            assert_eq!(ps, "4096");
            let kdf: String = conn.query_row("PRAGMA kdf_iter", [], |r| r.get(0)).unwrap();
            assert_eq!(kdf, "1");
            let uv: i32 = conn
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .unwrap();
            assert_eq!(uv, VAULT_SCHEMA_VERSION);
        }

        // Re-open with kdf_iter = 1 (< 30 ms on APFS incl. WAL init vs ~200+ ms for 256k PBKDF2) + wrong key rejection
        let t0 = Instant::now();
        let conn2 = open_vault_db(&db_path, &k_db).unwrap();
        let elapsed = t0.elapsed();
        drop(conn2);
        #[cfg(not(debug_assertions))]
        assert!(
            elapsed < std::time::Duration::from_millis(30),
            "reopen took {elapsed:?}"
        );
        let _ = elapsed;

        assert!(open_vault_db(&db_path, &[0xFFu8; 32]).is_err());

        // Verify disk bytes are encrypted (not SQLite magic plaintext)
        let raw_db = std::fs::read(&db_path).unwrap();
        assert!(!raw_db.starts_with(b"SQLite format 3\0"));

        // WebP lossless preview round-trip
        let mut rgb = vec![0u8; 64 * 64 * 3];
        for (i, b) in rgb.iter_mut().enumerate() {
            *b = ((i * 17) % 251) as u8;
        }
        let lossless = encode_webp_preview_lossless(&rgb, 64, 64).unwrap();
        let (w1, h1, dec1, _) = decode_webp_preview(&lossless).unwrap();
        assert_eq!((w1, h1), (64, 64));
        assert_eq!(dec1, rgb);

        std::fs::remove_dir_all(&dir).ok();
    }
}
