// SPDX-License-Identifier: MPL-2.0

//! ShareExtension `HPKE` ingress draining: decrypts sealed `import_*.hpke` payloads strictly into
//! volatile RAM, audits/renders previews through `pdf_import`, commits to CAS + SQLCipher, and
//! quarantines malformed files so one bad import never stalls subsequent drains.

use std::collections::HashSet;
use std::fs::File;
use std::path::{Path, PathBuf};

use macrodoc_imaging::DocUlid;
use macrodoc_vault::{
    ArtifactKind, CasStore, HpkeKeypair, NewDocumentRecord, NewPageRecord,
    encode_webp_preview_lossless, insert_document_aligned, open_vault_db,
};
use zeroize::Zeroizing;

use crate::OCR_PENDING_TAG;
use crate::pdf_import::{
    DangerousActionMode, MAX_IMPORT_PDF_BYTES, inspect_and_render_first_page_preview,
};

use super::{
    VaultOpError, encode_placeholder_preview_webp, now_unix_ms, slugify_title, utc_date_iso,
};

pub fn drain_hpke_ingress(
    vault_root: &Path,
    outbox_root: &Path,
    k_db: &[u8; 32],
    k_cas: &[u8; 32],
    sk_ingress_32: &[u8; 32],
) -> Result<u32, VaultOpError> {
    let mut dirs = vec![
        vault_root.join("staged_ingress"),
        outbox_root.join("staged_ingress"),
    ];
    if let Some(p) = vault_root.parent() {
        dirs.push(p.join("staged_ingress"));
    }
    if let Some(p) = outbox_root.parent() {
        dirs.push(p.join("staged_ingress"));
    }
    drain_hpke_ingress_dirs(vault_root, &dirs, k_db, k_cas, sk_ingress_32)
}

pub fn drain_hpke_ingress_dir(
    vault_root: &Path,
    outbox_root: &Path,
    ingress_dir: &Path,
    k_db: &[u8; 32],
    k_cas: &[u8; 32],
    sk_ingress_32: &[u8; 32],
) -> Result<u32, VaultOpError> {
    let mut dirs = vec![
        ingress_dir.to_path_buf(),
        vault_root.join("staged_ingress"),
        outbox_root.join("staged_ingress"),
    ];
    if let Some(p) = vault_root.parent() {
        dirs.push(p.join("staged_ingress"));
    }
    if let Some(p) = outbox_root.parent() {
        dirs.push(p.join("staged_ingress"));
    }
    drain_hpke_ingress_dirs(vault_root, &dirs, k_db, k_cas, sk_ingress_32)
}

/// Renames a sealed import that cannot be ingested so one bad file no longer aborts every
/// later drain. The ciphertext stays on disk under `*.quarantined` for manual recovery.
fn quarantine_sealed_import(path: &Path) {
    let mut quarantined = path.as_os_str().to_owned();
    quarantined.push(".quarantined");
    if std::fs::rename(path, &quarantined).is_err() {
        std::fs::remove_file(path).ok();
    }
}

fn drain_hpke_ingress_dirs(
    vault_root: &Path,
    candidate_dirs: &[PathBuf],
    k_db: &[u8; 32],
    k_cas: &[u8; 32],
    sk_ingress_32: &[u8; 32],
) -> Result<u32, VaultOpError> {
    let kp = HpkeKeypair::from_seed_ikm(sk_ingress_32);

    let mut seen_dirs = HashSet::new();
    let mut unique_dirs = Vec::new();
    for raw_dir in candidate_dirs {
        if !raw_dir.exists() {
            continue;
        }
        let canon = std::fs::canonicalize(raw_dir).unwrap_or_else(|_| raw_dir.clone());
        if seen_dirs.insert(canon.clone()) {
            unique_dirs.push(canon);
        }
    }

    let mut total_drained = 0u32;
    for dir in unique_dirs {
        let entries = std::fs::read_dir(&dir)
            .map_err(|e| VaultOpError::Unavailable(format!("read staged_ingress: {e}")))?;
        for entry in entries.flatten() {
            let path = entry.path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with("import_") && name.ends_with(".hpke") && path.is_file() {
                let Ok(mut src) = File::open(&path) else {
                    quarantine_sealed_import(&path);
                    continue;
                };
                // Decrypt strictly into volatile RAM (never write plaintext PDF to flash) and
                // enforce sandboxed PDF threat/bomb limits before ingesting into the vault.
                let mut bytes = Zeroizing::new(Vec::new());
                let dec_res =
                    kp.open_stream_hpke(&mut src, &mut *bytes, MAX_IMPORT_PDF_BYTES as u64);
                drop(src);
                if dec_res.is_err() {
                    quarantine_sealed_import(&path);
                    continue;
                }
                let Ok((_audit, page1_opt)) =
                    inspect_and_render_first_page_preview(&bytes, DangerousActionMode::Reject, 240)
                else {
                    quarantine_sealed_import(&path);
                    continue;
                };
                let prev_webp_res = match page1_opt {
                    Some(page1) => {
                        encode_webp_preview_lossless(&page1.rgb8, page1.width, page1.height)
                            .map_err(|e| VaultOpError::Unavailable(format!("preview encode: {e}")))
                    }
                    None => encode_placeholder_preview_webp(),
                };
                let Ok(prev_webp) = prev_webp_res else {
                    quarantine_sealed_import(&path);
                    continue;
                };
                let mut conn = open_vault_db(&vault_root.join("db/macrodoc.sqlite"), k_db)
                    .map_err(|e| {
                        VaultOpError::Unavailable(format!("open vault db for import: {e}"))
                    })?;
                let cas = CasStore::new(vault_root)
                    .map_err(|e| VaultOpError::Unavailable(format!("open CAS: {e}")))?;
                let now_ms = now_unix_ms();
                let pdf_c = cas
                    .commit_bytes(&mut conn, k_cas, ArtifactKind::ArchivalPdf, &bytes, now_ms)
                    .map_err(|e| VaultOpError::Unavailable(format!("CAS commit import: {e}")))?;
                let prev_c = cas
                    .commit_bytes(
                        &mut conn,
                        k_cas,
                        ArtifactKind::PagePreviewWebp,
                        &prev_webp,
                        now_ms,
                    )
                    .map_err(|e| VaultOpError::Unavailable(format!("CAS prev: {e}")))?;
                let ocr_c = cas
                    .commit_bytes(&mut conn, k_cas, ArtifactKind::OcrTokensJson, b"{}", now_ms)
                    .map_err(|e| VaultOpError::Unavailable(format!("CAS ocr: {e}")))?;
                let doc_id = DocUlid::new().to_string();
                let _ = insert_document_aligned(
                    &mut conn,
                    &NewDocumentRecord {
                        doc_id,
                        batch_uuid: None,
                        title: format!("Imported {name}"),
                        slug: slugify_title(name),
                        doc_date: utc_date_iso(now_ms / 1000),
                        correspondent_name: None,
                        doc_type_name: None,
                        tags_flat: OCR_PENDING_TAG.to_owned(),
                        asn: None,
                        pdf_sha256: pdf_c.sha256.to_hex(),
                        sidecar_sha256: None,
                        extracted_kv_text: String::new(),
                        pages: vec![NewPageRecord {
                            page_num: 1,
                            preview_sha256: prev_c.sha256.to_hex(),
                            ocr_json_sha256: ocr_c.sha256.to_hex(),
                            ocr_plain_text: String::new(),
                        }],
                        fields: vec![],
                        barcodes: vec![],
                        now_ms,
                    },
                )
                .map_err(|e| VaultOpError::Unavailable(format!("insert import: {e}")))?;
                std::fs::remove_file(&path).ok();
                total_drained += 1;
            }
        }
    }
    Ok(total_drained)
}
