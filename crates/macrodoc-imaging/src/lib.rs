// SPDX-License-Identifier: MPL-2.0

//! Pure-Rust domain types, deterministic IEEE-754 imaging kernels (`G = H + delta`, `Lanczos-3`,
//! morphological illumination envelope), lossless `Segment Type 39` JBIG2, and streaming `PDF/A-3u` writer.

#![forbid(unsafe_code)]

pub mod arap_solver;
pub mod grid_raster;
pub mod jbig2_seg39;
pub mod mrc_writer;
pub mod tile_pipeline;
pub mod tile_pool;
pub mod types;

pub use arap_solver::{
    ArapConfig, ArapInputMesh, ArapSolveResult, MESH_COLS, MESH_ROWS, MIN_DET_J,
    ProjectiveHomography, check_boundary_injectivity, estimate_page_aspect_and_dims,
    fit_dlt_homography_from_grid, sample_homography_grid, solve_4corner_homography,
    solve_piecewise_arap,
};
pub use grid_raster::{GridRasterStats, rasterize_displacement_grid};
pub use jbig2_seg39::{
    Jbig2Error, MaskEncodedStream, SEG_TYPE_END_OF_PAGE,
    SEG_TYPE_IMMEDIATE_LOSSLESS_GENERIC_REGION, SEG_TYPE_PAGE_INFO, audit_jbig2_stream_segments,
    decode_flate_1bit_fallback, encode_lossless_mask_verified_packed,
};
pub use mrc_writer::{
    PdfAttachment, PdfAttachmentRelationship, PdfBuildError, PdfPageInput, PdfTextSpan,
    StreamingPageAccumulator, StreamingPdfA3uBuilder, StreamingPdfPageMeta, build_pdfa_3u_document,
    build_pdfa_3u_document_with_attachments, format_utc_iso8601, resolve_pdf_timestamp_secs,
    unix_seconds_to_utc_ymdhms,
};
pub use tile_pipeline::{
    ProcessedTileOutput, RawImageView, SourceImageView, build_illumination_grid,
    build_illumination_grid_for_document, compute_tile_source_bounds, connected_bg_residual_max,
    extract_nv12_window_rgb8, process_document_tile, process_document_tile_source,
    process_document_tile_with_origin, register_worker_init_hook, run_parallel_jobs,
    yuv_bt601_to_srgb_u8,
};
pub use tile_pool::{ExternalFrameHandle, OutputTilePoolScheduler, PoolSlotId, TILE_POOL_BYTES};
pub use types::*;
