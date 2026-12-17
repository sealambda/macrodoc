// SPDX-License-Identifier: MPL-2.0

//! Still-capture ingestion (resident NV12 or encrypted `VolatileSpool` strips),
//! proxy analysis, page finalization, and interactive quad/mesh override application.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::lock_unpoisoned;

use macrodoc_engine::page_pipeline::{
    ILLUM_H, ILLUM_W, PageSource, RESIDENT_BATCH_SOURCE_CAP_BYTES, SPOOL_STRIP_ROWS,
    SpooledSourceStrip, build_page_illumination, fit_page_dims,
};
use macrodoc_imaging::CaptureProfile;
use macrodoc_imaging::arap_solver::{ArapConfig, estimate_page_aspect_and_dims};
use macrodoc_imaging::grid_raster::rasterize_displacement_grid;
use macrodoc_ml::{DecodedBarcode, build_docseg_ycrcb_hp, decode_barcodes_with_consensus};
use macrodoc_vault::VolatileSpool;

use super::docseg_quad::{
    apply_docseg_to_telemetry, build_arap_mesh_from_quad, render_dewarped_thumbnail_rgba8,
};
use super::surface::LockedHardwareFrame;
use super::telemetry::{PreviewTelemetry, compute_preview_telemetry};
use super::{MACRODOC_ERR_INK_OVERLAP, MacrodocEngineHandle, StoredPage, VF_H, VF_W};

/// Removes its spool handles on drop; clear `handles` once something else owns them.
struct SpoolHandlesGuard<'a> {
    spool: &'a VolatileSpool,
    handles: Vec<u64>,
}

impl<'a> SpoolHandlesGuard<'a> {
    fn new(spool: &'a VolatileSpool) -> Self {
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

fn capture_page_source_from_locked(
    eng: &MacrodocEngineHandle,
    locked: &LockedHardwareFrame,
    roi: (u32, u32, u32, u32),
    strip_guard: &mut SpoolHandlesGuard<'_>,
) -> Result<PageSource, i32> {
    let (_cx, _cy, active_w, active_h) = roi;
    let existing_resident_bytes: usize = lock_unpoisoned(&eng.pages)
        .values()
        .map(|p| p.source.resident_bytes())
        .sum();
    if let Some(video_range) = locked.is_nv12_compatible() {
        let y_len = (active_w as usize) * (active_h as usize);
        let uv_stride = (active_w as usize).div_ceil(2) * 2;
        let uv_len = uv_stride * (active_h as usize).div_ceil(2);
        if existing_resident_bytes.saturating_add(y_len + uv_len) <= RESIDENT_BATCH_SOURCE_CAP_BYTES
        {
            let mut y_plane = vec![0u8; y_len];
            let mut uv_plane = vec![0u8; uv_len];
            locked.copy_roi_strip_nv12(roi, 0, active_h, &mut y_plane, &mut uv_plane);
            return Ok(PageSource::ResidentNv12 {
                y_plane: Arc::new(y_plane),
                uv_plane: Arc::new(uv_plane),
                video_range,
            });
        }
        let mut strips = Vec::new();
        let max_rows = SPOOL_STRIP_ROWS.min(active_h);
        let mut strip_buf = vec![
            0u8;
            (active_w as usize) * (max_rows as usize)
                + uv_stride * (max_rows as usize).div_ceil(2)
        ];
        let mut y_off = 0u32;
        while y_off < active_h {
            let rows = (active_h - y_off).min(SPOOL_STRIP_ROWS);
            let sy_len = (active_w as usize) * (rows as usize);
            let suv_len = uv_stride * (rows as usize).div_ceil(2);
            let (out_y, rest) = strip_buf.split_at_mut(sy_len);
            let out_uv = &mut rest[..suv_len];
            locked.copy_roi_strip_nv12(roi, y_off, rows, out_y, out_uv);
            let Ok(spool_handle) = eng.spool.write_encrypted(
                &format!("still_nv12_y{y_off}"),
                &strip_buf[..sy_len + suv_len],
            ) else {
                return Err(-4);
            };
            strip_guard.handles.push(spool_handle);
            strips.push(SpooledSourceStrip {
                spool_handle,
                y_start: y_off,
                rows,
            });
            y_off += rows;
        }
        return Ok(PageSource::SpooledNv12Strips {
            strips,
            video_range,
        });
    }

    let rgb_len = (active_w as usize) * (active_h as usize) * 3;
    if existing_resident_bytes.saturating_add(rgb_len) <= RESIDENT_BATCH_SOURCE_CAP_BYTES {
        let mut rgb_buf = vec![0u8; rgb_len];
        locked.copy_roi_strip_rgb8(roi, 0, active_h, &mut rgb_buf);
        return Ok(PageSource::ResidentRgb8(Arc::new(rgb_buf)));
    }
    let mut strips = Vec::new();
    let mut strip_buf =
        vec![0u8; (active_w as usize) * (SPOOL_STRIP_ROWS.min(active_h) as usize) * 3];
    let mut y_off = 0u32;
    while y_off < active_h {
        let rows = (active_h - y_off).min(SPOOL_STRIP_ROWS);
        let byte_len = (active_w as usize) * (rows as usize) * 3;
        let slice = &mut strip_buf[..byte_len];
        locked.copy_roi_strip_rgb8(roi, y_off, rows, slice);
        let Ok(spool_handle) = eng.spool.write_encrypted(&format!("still_y{y_off}"), slice) else {
            return Err(-4);
        };
        strip_guard.handles.push(spool_handle);
        strips.push(SpooledSourceStrip {
            spool_handle,
            y_start: y_off,
            rows,
        });
        y_off += rows;
    }
    Ok(PageSource::SpooledRgb8Strips(strips))
}

struct StillProxyAnalysis {
    proxy_rgb8: Vec<u8>,
    proxy_w: u32,
    proxy_h: u32,
    source_barcode: Option<DecodedBarcode>,
    quad_uv: [[f32; 2]; 4],
    glare_occluded: bool,
    margin_thumb_warning: bool,
}

fn analyze_still_capture_proxy(
    eng: &MacrodocEngineHandle,
    locked: &LockedHardwareFrame,
    roi: (u32, u32, u32, u32),
) -> Result<StillProxyAnalysis, i32> {
    let (_cx, _cy, active_w, active_h) = roi;
    let (proxy_w, proxy_h) = if active_w > active_h {
        (ILLUM_W.min(active_w).max(32), ILLUM_H.min(active_h).max(32))
    } else {
        (ILLUM_H.min(active_w).max(32), ILLUM_W.min(active_h).max(32))
    };
    let proxy_rgb8 = locked.downsample_roi_rgb8(roi, proxy_w, proxy_h);
    let proxy_luma: Vec<u8> = proxy_rgb8
        .as_chunks::<3>()
        .0
        .iter()
        .map(|px| ((px[0] as u32 * 54 + px[1] as u32 * 183 + px[2] as u32 * 19) >> 8) as u8)
        .collect();
    let source_barcode =
        decode_barcodes_with_consensus(&proxy_luma, proxy_w as usize, proxy_h as usize, None);
    let PreviewTelemetry {
        mut doc_confidence,
        glare_clipped_ratio,
        mut thumb_touches_ink_moat,
        mut margin_thumb_warning,
        mut quad_uv,
        ..
    } = compute_preview_telemetry(&proxy_rgb8, proxy_w, proxy_h);
    let vf_rgb = if proxy_w == VF_W && proxy_h == VF_H {
        None
    } else {
        Some(locked.downsample_roi_rgb8(roi, VF_W, VF_H))
    };
    let nn_buf = build_docseg_ycrcb_hp(vf_rgb.as_deref().unwrap_or(&proxy_rgb8), VF_W, VF_H);
    if let Ok(Some(ds_out)) = eng.run_cached_docseg(&nn_buf) {
        apply_docseg_to_telemetry(
            &ds_out,
            &mut doc_confidence,
            &mut thumb_touches_ink_moat,
            &mut margin_thumb_warning,
            &mut quad_uv,
        );
    }
    let _ = doc_confidence;
    if thumb_touches_ink_moat {
        return Err(MACRODOC_ERR_INK_OVERLAP);
    }
    Ok(StillProxyAnalysis {
        proxy_rgb8,
        proxy_w,
        proxy_h,
        source_barcode,
        quad_uv,
        glare_occluded: glare_clipped_ratio > 0.10,
        margin_thumb_warning,
    })
}

pub(super) fn finalize_still_capture_page(
    eng: &MacrodocEngineHandle,
    batch_session_id: u64,
    focal_length_px: f32,
    locked: &LockedHardwareFrame,
    roi: (u32, u32, u32, u32),
) -> Result<u64, i32> {
    let (_cx, _cy, active_w, active_h) = roi;
    let StillProxyAnalysis {
        proxy_rgb8,
        proxy_w,
        proxy_h,
        source_barcode,
        quad_uv,
        glare_occluded,
        margin_thumb_warning,
    } = analyze_still_capture_proxy(eng, locked, roi)?;

    let sx_max = active_w.saturating_sub(1).max(1) as f32;
    let sy_max = active_h.saturating_sub(1).max(1) as f32;
    let corners_px = [
        [quad_uv[0][0] * sx_max, quad_uv[0][1] * sy_max],
        [quad_uv[1][0] * sx_max, quad_uv[1][1] * sy_max],
        [quad_uv[2][0] * sx_max, quad_uv[2][1] * sy_max],
        [quad_uv[3][0] * sx_max, quad_uv[3][1] * sy_max],
    ];
    let (_est_aspect, mut est_doc_dims) =
        estimate_page_aspect_and_dims(corners_px, active_w, active_h, focal_length_px, None);

    let mut strip_guard = SpoolHandlesGuard::new(&eng.spool);
    let page_source = capture_page_source_from_locked(eng, locked, roi, &mut strip_guard)?;
    let (mesh, solved) = eng.solve_mesh_with_optional_uvdoc(
        &proxy_rgb8,
        [proxy_w, proxy_h],
        est_doc_dims,
        [active_w, active_h],
        quad_uv,
    )?;
    if solved.cam_uv.len() == mesh.rows * mesh.cols && mesh.world_3d.len() == mesh.rows * mesh.cols
    {
        let c_corners = [
            solved.cam_uv[0],
            solved.cam_uv[mesh.cols - 1],
            solved.cam_uv[(mesh.rows - 1) * mesh.cols],
            solved.cam_uv[mesh.rows * mesh.cols - 1],
        ];
        let w_corners = [
            mesh.world_3d[0],
            mesh.world_3d[mesh.cols - 1],
            mesh.world_3d[(mesh.rows - 1) * mesh.cols],
            mesh.world_3d[mesh.rows * mesh.cols - 1],
        ];
        let (_a, dims_from_mesh) = estimate_page_aspect_and_dims(
            c_corners,
            active_w,
            active_h,
            focal_length_px,
            Some(w_corners),
        );
        est_doc_dims = dims_from_mesh;
    }
    let [doc_w, doc_h] = est_doc_dims;
    let (grid_w, grid_h) = if doc_h >= doc_w {
        (384, 512)
    } else {
        (512, 384)
    };
    let (grid, stats) = rasterize_displacement_grid(
        &solved,
        &mesh,
        [grid_w, grid_h],
        [doc_w, doc_h],
        ArapConfig::default().min_det_j,
    );
    let min_det_j = solved.min_det_j.min(stats.min_dense_det_j);
    let boundary_simple = solved.boundary_simple && stats.dense_boundary_simple;
    let illum = build_page_illumination(&proxy_rgb8, proxy_w, proxy_h, active_w, active_h, &grid);
    let (thumb_rgba, thumb_w, thumb_h) = render_dewarped_thumbnail_rgba8(
        &proxy_rgb8,
        [proxy_w, proxy_h],
        [active_w, active_h],
        &grid,
        &illum,
        CaptureProfile::ProfileAMrc,
    );

    let page_id = eng.alloc_page_id();
    strip_guard.handles.clear();
    eng.auto_shutter_armed.store(false, Ordering::Relaxed);
    lock_unpoisoned(&eng.pages).insert(
        page_id,
        StoredPage {
            batch_session_id,
            order_index: page_id,
            src_w: active_w,
            src_h: active_h,
            doc_w,
            doc_h,
            focal_length_px,
            source_barcode,
            barcode_hint_bbox_norm: None,
            source: page_source,
            proxy_rgb8,
            proxy_w,
            proxy_h,
            mesh,
            grid: Arc::new(grid),
            illum: Arc::new(illum),
            min_det_j,
            boundary_simple,
            profile: CaptureProfile::ProfileAMrc,
            glare_occluded,
            margin_thumb_warning,
            thumbnail_rgba: Some(Arc::new(thumb_rgba)),
            thumb_w,
            thumb_h,
            compare_cache: None,
        },
    );
    *lock_unpoisoned(&eng.active_batch_session_id) = Some(batch_session_id);
    Ok(page_id)
}

pub(super) fn apply_user_control_override_to_page(
    page: &mut StoredPage,
    floats: &[f32],
) -> Result<(), i32> {
    if floats.iter().any(|f| !f.is_finite()) {
        return Err(-2);
    }
    let pairs: Vec<[f32; 2]> = floats.as_chunks::<2>().0.to_vec();
    let all_normalized = pairs
        .iter()
        .all(|&[u, v]| (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v));
    let to_src_px = |[u, v]: [f32; 2]| -> [f32; 2] {
        if all_normalized {
            [u * (page.src_w - 1) as f32, v * (page.src_h - 1) as f32]
        } else {
            [
                u.clamp(0.0, (page.src_w - 1) as f32),
                v.clamp(0.0, (page.src_h - 1) as f32),
            ]
        }
    };

    if pairs.len() == 4 {
        let norm_quad = if all_normalized {
            [pairs[0], pairs[1], pairs[2], pairs[3]]
        } else {
            let inv_w = 1.0 / (page.src_w - 1).max(1) as f32;
            let inv_h = 1.0 / (page.src_h - 1).max(1) as f32;
            [
                [pairs[0][0] * inv_w, pairs[0][1] * inv_h],
                [pairs[1][0] * inv_w, pairs[1][1] * inv_h],
                [pairs[2][0] * inv_w, pairs[2][1] * inv_h],
                [pairs[3][0] * inv_w, pairs[3][1] * inv_h],
            ]
        };
        let sx_max = (page.src_w - 1).max(1) as f32;
        let sy_max = (page.src_h - 1).max(1) as f32;
        let corners_px = [
            [norm_quad[0][0] * sx_max, norm_quad[0][1] * sy_max],
            [norm_quad[1][0] * sx_max, norm_quad[1][1] * sy_max],
            [norm_quad[2][0] * sx_max, norm_quad[2][1] * sy_max],
            [norm_quad[3][0] * sx_max, norm_quad[3][1] * sy_max],
        ];
        let (_aspect, [new_doc_w, new_doc_h]) = estimate_page_aspect_and_dims(
            corners_px,
            page.src_w,
            page.src_h,
            page.focal_length_px,
            None,
        );
        page.doc_w = new_doc_w;
        page.doc_h = new_doc_h;
        let mut updated = build_arap_mesh_from_quad(
            page.mesh.rows,
            page.mesh.cols,
            page.doc_w,
            page.doc_h,
            page.src_w,
            page.src_h,
            norm_quad,
        );
        let (last_r, last_c) = (updated.rows - 1, updated.cols - 1);
        for &(r, c) in &[(0, 0), (0, last_c), (last_r, 0), (last_r, last_c)] {
            updated.vertex_weights[r * updated.cols + c] = 8.0;
        }
        page.mesh = updated;
    } else if pairs.len() == page.mesh.cam_uv_init.len() {
        for (idx, p) in pairs.into_iter().enumerate() {
            page.mesh.cam_uv_init[idx] = to_src_px(p);
            page.mesh.vertex_weights[idx] = 4.0;
        }
    } else {
        let n = page.mesh.cam_uv_init.len();
        for (k, p) in pairs.iter().enumerate() {
            let idx = ((k * n) / pairs.len()).min(n - 1);
            page.mesh.cam_uv_init[idx] = to_src_px(*p);
            page.mesh.vertex_weights[idx] = 6.0;
        }
    }
    Ok(())
}

fn downsample_rgb8_bilinear_fast(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Vec<u8> {
    let mut out = vec![0u8; (dst_w as usize) * (dst_h as usize) * 3];
    for y in 0..dst_h {
        let sy = (((y as u64) * (src_h as u64)) / (dst_h.max(1) as u64))
            .min(u64::from(src_h.saturating_sub(1))) as usize;
        for x in 0..dst_w {
            let sx = (((x as u64) * (src_w as u64)) / (dst_w.max(1) as u64))
                .min(u64::from(src_w.saturating_sub(1))) as usize;
            let s = (sy * (src_w as usize) + sx) * 3;
            let d = ((y as usize) * (dst_w as usize) + (x as usize)) * 3;
            out[d..d + 3].copy_from_slice(&src[s..s + 3]);
        }
    }
    out
}

fn capture_rgb8_page_source(
    eng: &MacrodocEngineHandle,
    rgb8: Vec<u8>,
    width: u32,
    height: u32,
    strip_guard: &mut SpoolHandlesGuard<'_>,
) -> Result<PageSource, i32> {
    let existing_resident_bytes: usize = lock_unpoisoned(&eng.pages)
        .values()
        .map(|p| p.source.resident_bytes())
        .sum();
    if existing_resident_bytes.saturating_add(rgb8.len()) <= RESIDENT_BATCH_SOURCE_CAP_BYTES {
        return Ok(PageSource::ResidentRgb8(Arc::new(rgb8)));
    }
    let mut strips = Vec::new();
    let row_bytes = (width as usize) * 3;
    let mut y_off = 0u32;
    while y_off < height {
        let rows = (height - y_off).min(SPOOL_STRIP_ROWS);
        let start = (y_off as usize) * row_bytes;
        let end = ((y_off + rows) as usize) * row_bytes;
        let Ok(spool_handle) = eng
            .spool
            .write_encrypted(&format!("import_y{y_off}"), &rgb8[start..end])
        else {
            return Err(-4);
        };
        strip_guard.handles.push(spool_handle);
        strips.push(SpooledSourceStrip {
            spool_handle,
            y_start: y_off,
            rows,
        });
        y_off += rows;
    }
    Ok(PageSource::SpooledRgb8Strips(strips))
}

/// Ingests an EXIF-stripped OS-decoded `RGBA8` image into the active batch session so it flows
/// through DocSeg/UVDoc dewarp, interactive Batch Review, and Hold-to-Compare just like a scan.
pub(super) fn ingest_imported_rgba8_page(
    eng: &MacrodocEngineHandle,
    batch_session_id: u64,
    rgba8: &[u8],
    width: u32,
    height: u32,
) -> Result<u64, i32> {
    if width < 32 || height < 32 || width > 8192 || height > 8192 {
        return Err(-2);
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or(-2)?;
    if rgba8.len() != expected {
        return Err(-2);
    }
    let mut rgb8 = Vec::with_capacity((width as usize) * (height as usize) * 3);
    for px in rgba8.as_chunks::<4>().0 {
        rgb8.push(px[0]);
        rgb8.push(px[1]);
        rgb8.push(px[2]);
    }
    let (proxy_w, proxy_h) = if width > height {
        (ILLUM_W.min(width).max(32), ILLUM_H.min(height).max(32))
    } else {
        (ILLUM_H.min(width).max(32), ILLUM_W.min(height).max(32))
    };
    let proxy_rgb8 = downsample_rgb8_bilinear_fast(&rgb8, width, height, proxy_w, proxy_h);
    let proxy_luma: Vec<u8> = proxy_rgb8
        .as_chunks::<3>()
        .0
        .iter()
        .map(|px| ((px[0] as u32 * 54 + px[1] as u32 * 183 + px[2] as u32 * 19) >> 8) as u8)
        .collect();
    let source_barcode =
        decode_barcodes_with_consensus(&proxy_luma, proxy_w as usize, proxy_h as usize, None);

    let PreviewTelemetry {
        mut doc_confidence,
        glare_clipped_ratio,
        mut thumb_touches_ink_moat,
        mut margin_thumb_warning,
        mut quad_uv,
        ..
    } = compute_preview_telemetry(&proxy_rgb8, proxy_w, proxy_h);
    let vf_rgb = downsample_rgb8_bilinear_fast(&proxy_rgb8, proxy_w, proxy_h, VF_W, VF_H);
    let nn_buf = build_docseg_ycrcb_hp(&vf_rgb, VF_W, VF_H);
    if let Ok(Some(ds_out)) = eng.run_cached_docseg(&nn_buf) {
        apply_docseg_to_telemetry(
            &ds_out,
            &mut doc_confidence,
            &mut thumb_touches_ink_moat,
            &mut margin_thumb_warning,
            &mut quad_uv,
        );
    }
    let _ = (doc_confidence, thumb_touches_ink_moat, margin_thumb_warning);

    let mut strip_guard = SpoolHandlesGuard::new(&eng.spool);
    let page_source = capture_rgb8_page_source(eng, rgb8, width, height, &mut strip_guard)?;
    let est_doc_dims = fit_page_dims(width, height);
    let (mesh, solved) = eng.solve_mesh_with_optional_uvdoc(
        &proxy_rgb8,
        [proxy_w, proxy_h],
        est_doc_dims,
        [width, height],
        quad_uv,
    )?;
    let [doc_w, doc_h] = est_doc_dims;
    let (grid_w, grid_h) = if doc_h >= doc_w {
        (384, 512)
    } else {
        (512, 384)
    };
    let (grid, stats) = rasterize_displacement_grid(
        &solved,
        &mesh,
        [grid_w, grid_h],
        [doc_w, doc_h],
        ArapConfig::default().min_det_j,
    );
    let min_det_j = solved.min_det_j.min(stats.min_dense_det_j);
    let boundary_simple = solved.boundary_simple && stats.dense_boundary_simple;
    let illum = build_page_illumination(&proxy_rgb8, proxy_w, proxy_h, width, height, &grid);
    let (thumb_rgba, thumb_w, thumb_h) = render_dewarped_thumbnail_rgba8(
        &proxy_rgb8,
        [proxy_w, proxy_h],
        [width, height],
        &grid,
        &illum,
        CaptureProfile::ProfileAMrc,
    );

    let page_id = eng.alloc_page_id();
    strip_guard.handles.clear();
    lock_unpoisoned(&eng.pages).insert(
        page_id,
        StoredPage {
            batch_session_id,
            order_index: page_id,
            src_w: width,
            src_h: height,
            doc_w,
            doc_h,
            focal_length_px: 0.0,
            source_barcode,
            barcode_hint_bbox_norm: None,
            source: page_source,
            proxy_rgb8,
            proxy_w,
            proxy_h,
            mesh,
            grid: Arc::new(grid),
            illum: Arc::new(illum),
            min_det_j,
            boundary_simple,
            profile: CaptureProfile::ProfileAMrc,
            glare_occluded: glare_clipped_ratio > 0.10,
            margin_thumb_warning: false,
            thumbnail_rgba: Some(Arc::new(thumb_rgba)),
            thumb_w,
            thumb_h,
            compare_cache: None,
        },
    );
    *lock_unpoisoned(&eng.active_batch_session_id) = Some(batch_session_id);
    Ok(page_id)
}
