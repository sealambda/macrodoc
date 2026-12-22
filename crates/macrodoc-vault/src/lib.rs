// SPDX-License-Identifier: MPL-2.0

//! Cryptographic primitives (`MDOCSTR2`, HPKE ingress, `K_vault` hierarchy, `.mdocbackup`),
//! encrypted scratch spooling, 16 KB page-aligned RAM slabs, and `SQLCipher` + `FTS5` CAS vault.

pub mod cas;
pub mod curation;
pub mod db;
mod db_migrate;
pub mod hpke_ingress;
pub mod keystore_bridge;
pub mod mdocstr2;
pub mod query_parser;
pub mod recovery_backup;
pub mod search;
pub mod spool;
pub mod sqlcipher_provider;

pub use cas::{ArtifactKind, CasCommitOutcome, CasCommitStep, CasStore, SweepStats};
pub use curation::{
    BarcodeView, DeleteDocumentOutcome, DocumentDetail, DocumentListItem, DocumentQueryFilter,
    DocumentQueryPage, ExtractedFieldView, FieldReviewAction, MetadataUpdateRequest,
    delete_document, get_document_detail, list_all_tags, query_documents, review_extracted_field,
    store_page_preview_webp, suggest_clean_share_filename, update_document_metadata,
};
pub use db::{
    DocumentOrigin, FieldReviewState, NewBarcodeRecord, NewDocumentRecord, NewExtractedField,
    NewPageRecord, StorageError, VAULT_SCHEMA_VERSION, decode_webp_preview,
    encode_webp_preview_lossless, ensure_sqlite_extensions_registered,
    format_sqlcipher_raw_key_pragma, init_vault_schema, insert_document_aligned,
    open_sqlcipher_connection, open_vault_db, reindex_document,
};
pub use hpke_ingress::{HpkeKeypair, HpkeSealError, seal_fd_hpke};
pub use keystore_bridge::{
    HardwareKeyProtectionTier, IosKeychainDescriptor, KeystoreError, MlockedKey32,
    UNLOCKED_APP_SWITCH_GRACE, VaultSessionKeyring, current_process_footprint_bytes,
    encode_base64_url, open_outbox_job_meta, random_bytes_32, random_u64, seal_outbox_job_meta,
    unwrap_outbox_job_key, volatile_zeroize_and_verify, wrap_outbox_job_key,
};
pub use mdocstr2::{
    MDOCSTR2_CHUNK_PLAIN_LEN, MDOCSTR2_HEADER_LEN, MDOCSTR2_MAGIC, MDOCSTR2_TAG_LEN,
    MdocStreamCipher, MdocStreamHeader, MdocStreamRandomReader, MdocStreamReader, MdocStreamWriter,
    StreamAlgorithm, StreamError,
};
pub use query_parser::{ParsedQuery, merge_query_filter, parse_natural_query, utc_today_iso};
pub use recovery_backup::{
    BackupCasItem, BackupCasPath, BackupManifest, RecoveryError, RecoveryKey, RestoredVaultBackup,
    RestoredVaultBackupFiles, export_encrypted_backup, export_encrypted_backup_from_paths,
    restore_encrypted_backup, restore_encrypted_backup_to_dir,
};
pub use rusqlite;
pub use search::{SearchHit, build_safe_fts5_match_query, hybrid_search_rrf};
pub use spool::{ANON_PAGE_ALIGN, AnonRamSlab, SpoolEntryMeta, SpoolError, VolatileSpool};
pub use sqlcipher_provider::{ensure_custom_provider_linked, macrodoc_sqlcipher_aws_lc_setup};
