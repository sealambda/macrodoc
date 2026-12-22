// SPDX-License-Identifier: MPL-2.0

//! EXIF-stripped image import (`fileImporter` / `OpenDocument` / Share Extension `UTType.image`,
//! zero `Photos.framework`). Routes OS-decoded orientation-baked pixels through the single shipped
//! `page_pipeline` -> `PDF/A-3u` with `origin = 'import_image'`.

use std::path::Path;

use macrodoc_imaging::arap_solver::ArapInputMesh;
use macrodoc_imaging::{CaptureProfile, DocUlid, EnhancementParams, PixelFormat};
use macrodoc_vault::{
    ArtifactKind, CasStore, DocumentOrigin, NewBarcodeRecord, NewDocumentRecord, NewExtractedField,
    NewPageRecord, VolatileSpool, encode_webp_preview_lossless, insert_document_aligned,
    open_vault_db,
};

use crate::memory_governor::MemoryGovernor;
use crate::page_pipeline::{
    BatchPipelineConfig, MlPipelineOptions, PageCaptureInput, downsample_rgb8_nearest,
    run_rgb8_pages_pipeline_with_options,
};
use crate::vault_ops::VaultOpError;

/// Compact binary envelope sealed inside `import_img_*.hpke` by the pure-Swift Share Extension
/// (`[magic: 8][width: u32 LE][height: u32 LE][rgb8: w*h*3]`) so EXIF/GPS is stripped by OS
/// `ImageIO` before sealing and no extra image-decoder crate is needed in Rust.
pub const IMPORT_IMAGE_MAGIC: &[u8; 8] = b"MDOCIMG1";
pub const MAX_IMPORT_IMAGE_EDGE_PX: u32 = 8192;
pub const MAX_IMPORT_IMAGE_PIXELS: usize = 32_000_000;

/// Decodes a `MDOCIMG1` header + raw `RGB8` buffer with strict dimension and bounds checks.
pub fn parse_import_image_blob(bytes: &[u8]) -> Result<(u32, u32, &[u8]), VaultOpError> {
    if bytes.len() < 16 || &bytes[..8] != IMPORT_IMAGE_MAGIC {
        return Err(VaultOpError::InvalidConfig(
            "invalid MDOCIMG1 image header".to_owned(),
        ));
    }
    let width = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let height = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
    if width < 16
        || height < 16
        || width > MAX_IMPORT_IMAGE_EDGE_PX
        || height > MAX_IMPORT_IMAGE_EDGE_PX
    {
        return Err(VaultOpError::InvalidConfig(format!(
            "imported image dimensions {width}x{height} out of bounds"
        )));
    }
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| VaultOpError::InvalidConfig("image dimension overflow".to_owned()))?;
    if pixels > MAX_IMPORT_IMAGE_PIXELS {
        return Err(VaultOpError::InvalidConfig(
            "imported image exceeds 32 MP ceiling".to_owned(),
        ));
    }
    let expected_rgb_bytes = pixels
        .checked_mul(3)
        .ok_or_else(|| VaultOpError::InvalidConfig("image byte overflow".to_owned()))?;
    let rgb = &bytes[16..];
    if rgb.len() != expected_rgb_bytes {
        return Err(VaultOpError::InvalidConfig(format!(
            "MDOCIMG1 payload mismatch: got {} B, expected {expected_rgb_bytes} B",
            rgb.len()
        )));
    }
    Ok((width, height, rgb))
}

fn identity_mesh_for_image(width: u32, height: u32) -> ArapInputMesh {
    let rows = 17usize;
    let cols = 13usize;
    let n = rows * cols;
    let mut world_3d = Vec::with_capacity(n);
    let mut cam_uv_init = Vec::with_capacity(n);
    for r in 0..rows {
        let v = (r as f32) / ((rows - 1) as f32);
        for c in 0..cols {
            let u = (c as f32) / ((cols - 1) as f32);
            world_3d.push([u, v, 0.0]);
            cam_uv_init.push([u * (width - 1) as f32, v * (height - 1) as f32]);
        }
    }
    ArapInputMesh {
        rows,
        cols,
        world_3d,
        cam_uv_init,
        vertex_weights: vec![1.0; n],
        horiz_crease_prob: vec![0.0; (rows - 1) * cols],
        vert_crease_prob: vec![0.0; rows * (cols - 1)],
        textline_rows: Vec::new(),
    }
}

fn compute_preview_dims(w: u32, h: u32, max_dim: u32) -> (u32, u32) {
    let long = w.max(h).max(1);
    if long <= max_dim {
        return (w.max(1), h.max(1));
    }
    let scale = (max_dim as f32) / (long as f32);
    (
        ((w as f32) * scale).round().max(1.0) as u32,
        ((h as f32) * scale).round().max(1.0) as u32,
    )
}

/// Parameters for ingesting an EXIF-stripped OS-decoded `RGB8` image into the local vault.
pub struct ImageIngestArgs<'a> {
    pub vault_root: &'a Path,
    pub k_db: &'a [u8; 32],
    pub k_cas: &'a [u8; 32],
    pub rgb8: &'a [u8],
    pub dims: [u32; 2],
    pub title: &'a str,
    pub doc_date: &'a str,
    pub now_ms: i64,
}

fn collect_imported_image_metadata(
    out: &crate::page_pipeline::PipelineOutput,
) -> (Vec<NewExtractedField>, Vec<NewBarcodeRecord>) {
    let fields = out
        .extractions
        .iter()
        .map(|ext| NewExtractedField {
            field_kind: ext.field.clone(),
            currency_code: None,
            amount_minor_units: None,
            decimal_scale: None,
            norm_date: None,
            norm_code: None,
            page_num: (ext.page_index as i64) + 1,
            ocr_token_start: ext.token_span.map(|s| s[0] as i64).unwrap_or(-1),
            ocr_token_end: ext.token_span.map(|s| s[1] as i64).unwrap_or(-1),
            verbatim_ocr_span: ext.verbatim_ocr_text.clone(),
            validator_passed: ext.validator_proof.clone(),
            status: ext.status,
        })
        .collect();
    let barcodes = out
        .decoded_barcodes
        .iter()
        .enumerate()
        .filter_map(|(i, maybe)| {
            maybe.as_ref().map(|bc| NewBarcodeRecord {
                page_num: (i as i64) + 1,
                symbology: bc.symbology.clone(),
                raw_payload: bc.raw_payload.clone(),
                norm_payload: bc.raw_payload.trim().to_owned(),
                has_mandatory_checksum: bc.has_mandatory_checksum,
                parity_verified: bc.parity_verified,
                raw_bytes: bc.raw_bytes.clone(),
            })
        })
        .collect();
    (fields, barcodes)
}

fn slugify_import_title(title: &str) -> String {
    let slug: String = title
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .chars()
        .take(48)
        .collect();
    if slug.is_empty() {
        "imported-image".to_owned()
    } else {
        slug
    }
}

/// Runs an EXIF-stripped `RGB8` image through `page_pipeline` -> `PDF/A-3u` and commits it to
/// the local encrypted vault with `origin = DocumentOrigin::ImportImage` (zero outbox job).
pub fn ingest_rgb8_image_to_vault(args: ImageIngestArgs<'_>) -> Result<String, VaultOpError> {
    let [width, height] = args.dims;
    let spool_dir = args.vault_root.join("staging/img_import_spool");
    let spool = VolatileSpool::new(&spool_dir, 64 * 1024 * 1024)
        .map_err(|e| VaultOpError::Unavailable(format!("image import spool: {e}")))?;
    let mut gov = MemoryGovernor::default();

    let cfg = BatchPipelineConfig {
        title: args.title.to_owned(),
        profile: CaptureProfile::ProfileAMrc,
        dpi: 300,
        enhancement: EnhancementParams {
            profile: CaptureProfile::ProfileAMrc,
            dpi: 300,
            ..EnhancementParams::default()
        },
        timestamp_utc_secs: Some(args.now_ms / 1000),
    };
    let page = PageCaptureInput {
        raw_rgb8: args.rgb8,
        width,
        height,
        doc_dims: Some([width.min(2480), height.min(3508)]),
        format: PixelFormat::Nv12FullRange,
        mesh: identity_mesh_for_image(width, height),
        text_spans: Vec::new(),
        glare_occluded: false,
    };
    let ml_opts = MlPipelineOptions::from_env();
    let out = run_rgb8_pages_pipeline_with_options(&spool, &mut gov, &cfg, &ml_opts, &[page])
        .map_err(|e| VaultOpError::Unavailable(format!("image import pipeline: {e}")))?;
    drop(spool);
    std::fs::remove_dir_all(&spool_dir).ok();

    let (pw, ph) = compute_preview_dims(width, height, 240);
    let preview_rgb = downsample_rgb8_nearest(args.rgb8, width, height, pw, ph);
    let preview_webp = encode_webp_preview_lossless(&preview_rgb, pw, ph)
        .map_err(|e| VaultOpError::Unavailable(format!("image import preview webp: {e}")))?;

    let mut conn = open_vault_db(&args.vault_root.join("db/macrodoc.sqlite"), args.k_db)
        .map_err(|e| VaultOpError::Unavailable(format!("open vault db: {e}")))?;
    let cas = CasStore::new(args.vault_root)
        .map_err(|e| VaultOpError::Unavailable(format!("open CAS: {e}")))?;

    let pdf_c = cas
        .commit_bytes(
            &mut conn,
            args.k_cas,
            ArtifactKind::ArchivalPdf,
            &out.pdf_bytes,
            args.now_ms,
        )
        .map_err(|e| VaultOpError::Unavailable(format!("CAS pdf commit: {e}")))?;
    let prev_c = cas
        .commit_bytes(
            &mut conn,
            args.k_cas,
            ArtifactKind::PagePreviewWebp,
            &preview_webp,
            args.now_ms,
        )
        .map_err(|e| VaultOpError::Unavailable(format!("CAS preview commit: {e}")))?;
    let doc_id = DocUlid::new().to_string();
    let ocr_json = serde_json::to_vec(&serde_json::json!({
        "doc_id": &doc_id,
        "page_num": 1,
        "ocr_pending": out.ocr_pending,
        "tokens": out.page_ocr_tokens.first().cloned().unwrap_or_default(),
    }))
    .map_err(|e| VaultOpError::Unavailable(format!("serialize ocr json: {e}")))?;
    let ocr_c = cas
        .commit_bytes(
            &mut conn,
            args.k_cas,
            ArtifactKind::OcrTokensJson,
            &ocr_json,
            args.now_ms,
        )
        .map_err(|e| VaultOpError::Unavailable(format!("CAS ocr commit: {e}")))?;

    let final_slug = slugify_import_title(args.title);
    let (fields, barcodes) = collect_imported_image_metadata(&out);
    let _ = insert_document_aligned(
        &mut conn,
        &NewDocumentRecord {
            doc_id: doc_id.clone(),
            batch_uuid: None,
            title: args.title.to_owned(),
            slug: final_slug.clone(),
            doc_date: args.doc_date.to_owned(),
            correspondent_name: None,
            doc_type_name: None,
            tags: out.tags,
            asn: None,
            pdf_sha256: pdf_c.sha256.to_hex(),
            origin: DocumentOrigin::ImportImage,
            has_embedded_af: true,
            has_digital_sig: false,
            sync_filename_stem: Some(format!("{}_{final_slug}", args.doc_date)),
            pages: vec![NewPageRecord {
                page_num: 1,
                preview_sha256: Some(prev_c.sha256.to_hex()),
                ocr_json_sha256: ocr_c.sha256.to_hex(),
                ocr_plain_text: out.page_ocr_texts.into_iter().next().unwrap_or_default(),
            }],
            fields,
            barcodes,
            now_ms: args.now_ms,
        },
    )
    .map_err(|e| VaultOpError::Unavailable(format!("insert imported image doc: {e}")))?;

    Ok(doc_id)
}
