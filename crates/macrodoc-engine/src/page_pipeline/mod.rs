// SPDX-License-Identifier: MPL-2.0

//! Single shipped document/page execution pipeline shared by both the C ABI
//! (`macrodoc_frame_plane_export_active_batch_pdf_to_fd`) and `macrodoc-pipeline-bench` / E2E suites.
//!
//! Coordinates encrypted `VolatileSpool` strip assembly, deterministic table-driven
//! `macrodoc-imaging` CPU tile execution, 256-row streaming `rxing` barcode consensus,
//! dynamic `ort` OCR / layout, and band-streaming `Segment Type 39` `PDF/A-3u` assembly.

mod band_render;
mod ocr_stage;
mod prepare;

use std::sync::Arc;

use thiserror::Error;

use macrodoc_imaging::arap_solver::{ArapError, ArapInputMesh};
use macrodoc_imaging::tile_pool::OutputTilePoolScheduler;
use macrodoc_imaging::{
    BackwardDisplacementGrid, CaptureProfile, EnhancementParams, IlluminationGrid, PdfAttachment,
    PdfAttachmentRelationship, PdfBuildError, PdfTextSpan, PixelFormat, StreamingPdfA3uBuilder,
};
use macrodoc_ml::{
    DecodedBarcode, ExtractionStatus, GroundedExtraction, OcrPipelineError, OcrSessionConfig,
    OcrToken, OrtRuntimeConfig, PageOcrInput, extract_batch_grounded_fields,
};
use macrodoc_vault::{SpoolError, VolatileSpool};

use crate::document_record::{
    DocumentRecordBuildInput, DocumentRecordV1, MACRODOC_RECORD_DESCRIPTION,
    MACRODOC_RECORD_FILENAME, MACRODOC_RECORD_MIME, PageRecordV1,
};
use crate::memory_governor::{GovernorError, MemoryGovernor};

use band_render::process_page_direct_band_stream;
use ocr_stage::{OcrLayoutSessions, process_page_with_ocr};

pub use band_render::render_aligned_compare_pair_rgba8;
pub use prepare::{
    build_page_illumination, downsample_rgb8_nearest, fit_page_dims, grid_in_proxy_space,
    prepare_page_from_rgb8, spool_rgb8_strips,
};

pub const OCR_PENDING_TAG: &str = "macrodoc:ocr-pending";
pub const OCR_REVIEW_NEEDED_TAG: &str = "macrodoc:ocr-review-needed";

pub const SPOOL_STRIP_ROWS: u32 = 256;
pub const ILLUM_W: u32 = 512;
pub const ILLUM_H: u32 = 384;
/// Resident source cap per batch (`64 MiB`): keeps 1–2 full `4096x5120` NV12 captures (`31.5 MiB`
/// each) zero-copy in RAM while overflowing larger batches to encrypted `VolatileSpool` strips.
pub const RESIDENT_BATCH_SOURCE_CAP_BYTES: usize = 64 * 1024 * 1024;
pub(super) const STREAM_BAND_ROWS: u32 = SPOOL_STRIP_ROWS;
pub(super) const STREAM_CHUNK_PX: u32 = 256;

#[derive(Debug, Error)]
pub enum PipelineError {
    #[error("governor rejected transition: {0}")]
    Governor(#[from] GovernorError),
    #[error("encrypted spool failure: {0}")]
    Spool(#[from] SpoolError),
    #[error("ARAP solver failed: {0}")]
    Arap(#[from] ArapError),
    #[error("PDF/A-3u packaging failed: {0}")]
    Pdf(#[from] PdfBuildError),
    #[error("OCR pipeline failed: {0}")]
    Ocr(#[from] OcrPipelineError),
    #[error("empty page list")]
    EmptyPages,
    #[error("invalid pixel length for page dimensions")]
    InvalidPixels,
}

#[derive(Debug, Clone)]
pub struct BatchPipelineConfig {
    pub title: String,
    pub profile: CaptureProfile,
    pub dpi: u32,
    pub enhancement: EnhancementParams,
    pub timestamp_utc_secs: Option<i64>,
}

impl Default for BatchPipelineConfig {
    fn default() -> Self {
        Self {
            title: "Macrodoc Scan".to_owned(),
            profile: CaptureProfile::ProfileAMrc,
            dpi: 400,
            enhancement: EnhancementParams::default(),
            timestamp_utc_secs: None,
        }
    }
}

/// Optional runtime ML configuration (`ORT_DYLIB_PATH`, model packs root).
/// When absent (e.g. offline test environments without models), OCR enters explicit
/// `macrodoc:ocr-pending` status without fabricating synthetic tokens.
#[derive(Debug, Clone)]
pub struct MlPipelineOptions {
    pub ort: OrtRuntimeConfig,
    pub ocr_session: OcrSessionConfig,
    pub currency: [u8; 3],
    pub decimal_scale: u8,
    pub locale_hint_dmy: Option<bool>,
}

impl MlPipelineOptions {
    pub fn from_env() -> Self {
        Self {
            ort: OrtRuntimeConfig::from_env(),
            ocr_session: OcrSessionConfig::default(),
            currency: *b"USD",
            decimal_scale: 2,
            locale_hint_dmy: None,
        }
    }
}

pub struct PageCaptureInput<'a> {
    pub raw_rgb8: &'a [u8],
    pub width: u32,
    pub height: u32,
    pub doc_dims: Option<[u32; 2]>,
    pub format: PixelFormat,
    pub mesh: ArapInputMesh,
    pub text_spans: Vec<PdfTextSpan>,
    pub glare_occluded: bool,
}

#[derive(Debug, Clone)]
pub struct SpooledSourceStrip {
    pub spool_handle: u64,
    pub y_start: u32,
    pub rows: u32,
}

/// Source pixel backing for a captured page (`AGENTS.md §7`, `§8`).
/// Keeps active single/two-page captures directly in compact `NV12` (`1.5 B/px`) or `RGB8` RAM
/// without flash crypto round-trips, spilling overflow pages to encrypted `VolatileSpool` strips.
#[derive(Clone)]
pub enum PageSource {
    ResidentNv12 {
        y_plane: Arc<Vec<u8>>,
        uv_plane: Arc<Vec<u8>>,
        video_range: bool,
    },
    SpooledNv12Strips {
        strips: Vec<SpooledSourceStrip>,
        video_range: bool,
    },
    ResidentRgb8(Arc<Vec<u8>>),
    SpooledRgb8Strips(Vec<SpooledSourceStrip>),
}

impl PageSource {
    pub fn resident_bytes(&self) -> usize {
        match self {
            PageSource::ResidentNv12 {
                y_plane, uv_plane, ..
            } => y_plane.len() + uv_plane.len(),
            PageSource::ResidentRgb8(buf) => buf.len(),
            PageSource::SpooledNv12Strips { .. } | PageSource::SpooledRgb8Strips(_) => 0,
        }
    }

    pub fn spool_handles(&self) -> impl Iterator<Item = u64> + '_ {
        let slice: &[SpooledSourceStrip] = match self {
            PageSource::SpooledNv12Strips { strips, .. }
            | PageSource::SpooledRgb8Strips(strips) => strips.as_slice(),
            PageSource::ResidentNv12 { .. } | PageSource::ResidentRgb8(_) => &[],
        };
        slice.iter().map(|s| s.spool_handle)
    }
}

#[derive(Clone)]
pub struct PreparedPageJob {
    pub src_w: u32,
    pub src_h: u32,
    pub doc_w: u32,
    pub doc_h: u32,
    pub source: PageSource,
    pub grid: Arc<BackwardDisplacementGrid>,
    pub illum: Arc<IlluminationGrid>,
    pub profile: CaptureProfile,
    pub dpi: u32,
    pub enhancement: EnhancementParams,
    pub min_det_j: f32,
    pub boundary_simple: bool,
    pub extra_text_spans: Vec<PdfTextSpan>,
    pub source_barcode: Option<DecodedBarcode>,
    /// Optional OS-supplied barcode ROI in output-document normalized `[x0, y0, x1, y1]`.
    pub barcode_hint_bbox_norm: Option<[f32; 4]>,
    pub tag_id: u64,
    pub glare_occluded: bool,
}

pub struct PipelineRuntime<'a> {
    pub spool: &'a VolatileSpool,
    pub governor: &'a mut MemoryGovernor,
    pub tile_scheduler: &'a mut OutputTilePoolScheduler,
}

#[derive(Debug, Clone)]
pub struct PipelineOutput {
    pub pdf_bytes: Vec<u8>,
    pub spool_handles: Vec<u64>,
    pub processed_tiles: usize,
    pub min_det_j: f32,
    pub boundary_simple: bool,
    pub jbig2_roundtrip_xor_zero: bool,
    pub decoded_barcodes: Vec<Option<DecodedBarcode>>,
    pub extractions: Vec<GroundedExtraction>,
    pub ocr_pending: bool,
    pub tags: Vec<String>,
    pub page_ocr_texts: Vec<String>,
    pub page_ocr_tokens: Vec<Vec<OcrToken>>,
    pub combined_ocr_text: String,
}

pub(super) struct SpoolHandlesGuard<'a> {
    spool: &'a VolatileSpool,
    pub(super) handles: Vec<u64>,
}

impl<'a> SpoolHandlesGuard<'a> {
    pub(super) fn new(spool: &'a VolatileSpool) -> Self {
        Self {
            spool,
            handles: Vec::new(),
        }
    }
}

impl Drop for SpoolHandlesGuard<'_> {
    fn drop(&mut self) {
        for h in self.handles.drain(..) {
            self.spool.remove(h).ok();
        }
    }
}

pub(super) struct PageStageResult {
    pub(super) decoded_barcode: Option<DecodedBarcode>,
    pub(super) ocr_text: String,
    pub(super) ocr_tokens: Vec<OcrToken>,
    pub(super) text_spans: Vec<PdfTextSpan>,
    pub(super) processed_tiles: usize,
}

/// Emits an invisible `3 Tr` barcode text span only for short, single-line printable payloads
/// (`<= 128` chars, zero control characters) so binary/multi-line 2D codes (UIC/BCBP) stay
/// lossless in `/AF` `macrodoc.json` without polluting PDF text selection.
pub(super) fn barcode_text_span_if_searchable(
    bc: &DecodedBarcode,
    hint_bbox_norm: Option<[f32; 4]>,
) -> Option<PdfTextSpan> {
    let text = bc.raw_payload.trim();
    if text.is_empty() || text.chars().count() > 128 || text.chars().any(char::is_control) {
        return None;
    }
    Some(PdfTextSpan {
        text: text.to_owned(),
        bbox_norm: hint_bbox_norm.unwrap_or([0.05, 0.90, 0.45, 0.95]),
    })
}

struct RecordAttachMeta {
    ocr_pending: bool,
    min_det_j: f32,
    boundary_simple: bool,
}

fn attach_document_record_v1(
    pdf_builder: &mut StreamingPdfA3uBuilder,
    cfg: &BatchPipelineConfig,
    pages: &[PreparedPageJob],
    decoded_barcodes: &[Option<DecodedBarcode>],
    extractions: &[GroundedExtraction],
    meta: RecordAttachMeta,
) -> Result<bool, PipelineError> {
    let jbig2_roundtrip_xor_zero = pdf_builder.all_jbig2_xor_zero();
    let page_records: Vec<PageRecordV1> = pages
        .iter()
        .enumerate()
        .map(|(idx, job)| PageRecordV1 {
            page_num: idx + 1,
            width_px: job.doc_w,
            height_px: job.doc_h,
            glare_occluded: job.glare_occluded,
        })
        .collect();
    let doc_record = DocumentRecordV1::from_pipeline(DocumentRecordBuildInput {
        timestamp_utc_secs: pdf_builder.timestamp_utc_secs(),
        profile: cfg.profile,
        dpi: cfg.dpi,
        ocr_pending: meta.ocr_pending,
        min_det_j: meta.min_det_j,
        boundary_simple: meta.boundary_simple,
        jbig2_roundtrip_xor_zero,
        pages: page_records,
        decoded_barcodes,
        extractions,
    });
    let record_json = doc_record
        .to_canonical_json_bytes()
        .map_err(|e| PipelineError::Pdf(PdfBuildError::InvalidAttachment(e.to_string())))?;
    pdf_builder.add_attachment(PdfAttachment {
        filename: MACRODOC_RECORD_FILENAME.to_owned(),
        mime_type: MACRODOC_RECORD_MIME.to_owned(),
        description: MACRODOC_RECORD_DESCRIPTION.to_owned(),
        relationship: PdfAttachmentRelationship::Supplement,
        bytes: record_json,
    })?;
    Ok(jbig2_roundtrip_xor_zero)
}

/// Runs the single shipped end-to-end Macrodoc pipeline across prepared pages.
pub fn execute_prepared_pipeline(
    rt: &mut PipelineRuntime<'_>,
    cfg: &BatchPipelineConfig,
    ml_opts: &MlPipelineOptions,
    pages: &[PreparedPageJob],
) -> Result<PipelineOutput, PipelineError> {
    if pages.is_empty() {
        return Err(PipelineError::EmptyPages);
    }

    rt.governor.admit_phase3_ocr()?;

    let mut sessions = OcrLayoutSessions::load(ml_opts)?;
    let ocr_models_active = sessions.ocr_active();

    let mut pdf_builder = StreamingPdfA3uBuilder::new(&cfg.title);
    if let Some(ts) = cfg.timestamp_utc_secs {
        pdf_builder = pdf_builder.with_timestamp_utc_secs(ts);
    }

    let spool_handles: Vec<u64> = pages
        .iter()
        .flat_map(|p| p.source.spool_handles())
        .collect();
    let mut decoded_barcodes = Vec::with_capacity(pages.len());
    let mut extractions = Vec::new();
    let mut page_ocr_texts = Vec::with_capacity(pages.len());
    let mut page_ocr_tokens = Vec::with_capacity(pages.len());
    let mut combined_ocr_text = String::new();
    let mut total_processed_tiles = 0usize;
    let mut min_det_j = f32::INFINITY;
    let mut all_boundaries_simple = true;

    for job in pages {
        min_det_j = min_det_j.min(job.min_det_j);
        all_boundaries_simple &= job.boundary_simple;
        let tile_rects = OutputTilePoolScheduler::compute_page_tiles(job.doc_w, job.doc_h);

        let stage = if !ocr_models_active {
            process_page_direct_band_stream(rt, job, tile_rects.len(), &mut pdf_builder)?
        } else {
            process_page_with_ocr(rt, job, &tile_rects, &mut sessions, &mut pdf_builder)?
        };
        total_processed_tiles += stage.processed_tiles;
        decoded_barcodes.push(stage.decoded_barcode);
        for span in &stage.text_spans {
            combined_ocr_text.push_str(&span.text);
            combined_ocr_text.push('\n');
        }
        page_ocr_texts.push(stage.ocr_text);
        page_ocr_tokens.push(stage.ocr_tokens);
    }

    let batch_pages: Vec<PageOcrInput<'_>> = (0..pages.len())
        .map(|idx| PageOcrInput {
            page_index: idx,
            full_ocr_text: &page_ocr_texts[idx],
            tokens: &page_ocr_tokens[idx],
            decoded_barcode: decoded_barcodes[idx].as_ref(),
        })
        .collect();
    extractions.extend(extract_batch_grounded_fields(
        &batch_pages,
        ml_opts.currency,
        ml_opts.decimal_scale,
        ml_opts.locale_hint_dmy,
    ));
    for (idx, job) in pages.iter().enumerate() {
        if job.glare_occluded
            && !extractions
                .iter()
                .any(|e| e.page_index == idx && e.status == ExtractionStatus::NeedsReview)
        {
            extractions.push(GroundedExtraction {
                field: "glare_hazard".to_owned(),
                status: ExtractionStatus::NeedsReview,
                token_span: None,
                char_offsets: None,
                page_index: idx,
                bbox_norm: [0.0, 0.0, 1.0, 1.0],
                verbatim_ocr_text: String::new(),
                min_char_ocr_confidence: 0.0,
                glare_or_crease_hazard: true,
                normalized_value: None,
                validator_proof: "GLARE_OCCLUDED_OVERRIDE_NEEDS_REVIEW".to_owned(),
            });
        }
    }

    let ocr_pending = !ocr_models_active;
    let jbig2_roundtrip_xor_zero = attach_document_record_v1(
        &mut pdf_builder,
        cfg,
        pages,
        &decoded_barcodes,
        &extractions,
        RecordAttachMeta {
            ocr_pending,
            min_det_j,
            boundary_simple: all_boundaries_simple,
        },
    )?;
    let pdf_bytes = pdf_builder.finish()?;

    let mut tags = Vec::new();
    if ocr_pending {
        tags.push(OCR_PENDING_TAG.to_owned());
    }
    if extractions
        .iter()
        .any(|e| e.status == ExtractionStatus::NeedsReview)
        || pages.iter().any(|j| j.glare_occluded)
    {
        tags.push(OCR_REVIEW_NEEDED_TAG.to_owned());
    }

    Ok(PipelineOutput {
        pdf_bytes,
        spool_handles,
        processed_tiles: total_processed_tiles,
        min_det_j,
        boundary_simple: all_boundaries_simple,
        jbig2_roundtrip_xor_zero,
        decoded_barcodes,
        extractions,
        ocr_pending,
        tags,
        page_ocr_texts,
        page_ocr_tokens,
        combined_ocr_text,
    })
}

/// Runs the shipped pipeline on raw RGB8 pages using environment ML configuration.
pub fn run_rgb8_pages_pipeline(
    spool: &VolatileSpool,
    governor: &mut MemoryGovernor,
    cfg: &BatchPipelineConfig,
    pages: &[PageCaptureInput<'_>],
) -> Result<PipelineOutput, PipelineError> {
    let opts = MlPipelineOptions::from_env();
    run_rgb8_pages_pipeline_with_options(spool, governor, cfg, &opts, pages)
}

/// Runs the shipped pipeline on raw RGB8 pages with explicit ML / AdmissionBarrier options.
pub fn run_rgb8_pages_pipeline_with_options(
    spool: &VolatileSpool,
    governor: &mut MemoryGovernor,
    cfg: &BatchPipelineConfig,
    ml_opts: &MlPipelineOptions,
    pages: &[PageCaptureInput<'_>],
) -> Result<PipelineOutput, PipelineError> {
    if pages.is_empty() {
        return Err(PipelineError::EmptyPages);
    }
    let mut strip_guard = SpoolHandlesGuard::new(spool);
    let mut prepared = Vec::with_capacity(pages.len());
    for (idx, page) in pages.iter().enumerate() {
        let job = prepare_page_from_rgb8(spool, governor, cfg, idx, page)?;
        for h in job.source.spool_handles() {
            strip_guard.handles.push(h);
        }
        prepared.push(job);
    }

    let mut tile_scheduler = OutputTilePoolScheduler::new();
    let mut rt = PipelineRuntime {
        spool,
        governor,
        tile_scheduler: &mut tile_scheduler,
    };
    execute_prepared_pipeline(&mut rt, cfg, ml_opts, &prepared)
}

#[cfg(test)]
mod tests;
