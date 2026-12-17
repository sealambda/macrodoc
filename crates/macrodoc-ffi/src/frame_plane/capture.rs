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
#[cfg(not(target_os = "ios"))]
use macrodoc_engine::sensor_quad_to_display_uv;
use macrodoc_engine::{
    RotationDeg, display_quad_to_sensor_uv, is_valid_display_quad,
    upright_full_frame_quad_sensor_uv,
};
use macrodoc_imaging::CaptureProfile;
use macrodoc_imaging::arap_solver::{ArapConfig, estimate_page_aspect_and_dims};
use macrodoc_imaging::grid_raster::rasterize_displacement_grid;
#[cfg(not(target_os = "ios"))]
use macrodoc_ml::build_docseg_ycrcb_hp;
use macrodoc_ml::{DecodedBarcode, decode_barcodes_with_consensus};
use macrodoc_vault::VolatileSpool;

#[cfg(not(target_os = "ios"))]
use super::docseg_quad::extract_docseg_quad_sensor_uv;
use super::geometry::{build_arap_mesh_from_quad, render_dewarped_thumbnail_rgba8};
use super::glare::compute_glare_clipped_ratio;
use super::surface::LockedHardwareFrame;
use super::{
    FRAME_FLAG_HAS_EXTERNAL_QUAD, MacrodocEngineHandle, MacrodocExternalFrame, StoredPage, VF_H,
    VF_W,
};

pub(super) const FULL_DISPLAY_QUAD: [[f32; 2]; 4] =
    [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]];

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

pub(super) fn parse_external_quad(raw: &[f32; 8]) -> Option<[[f32; 2]; 4]> {
    let quad = [
        [raw[0], raw[1]],
        [raw[2], raw[3]],
        [raw[4], raw[5]],
        [raw[6], raw[7]],
    ];
    is_valid_display_quad(quad, 0.01).then_some(quad)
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
    quad_display_uv: [[f32; 2]; 4],
    sensor_quad_uv: [[f32; 2]; 4],
    geometry_fallback: bool,
    glare_occluded: bool,
}

/// Picks the page quad as `(display quad, sensor quad, geometry_fallback)`: the shell's detector
/// quad, then ONNX `DocSeg`, then the full upright frame flagged as a fallback.
fn resolve_still_quad(
    eng: &MacrodocEngineHandle,
    frame: &MacrodocExternalFrame,
    rotation_deg: RotationDeg,
    locked: &LockedHardwareFrame,
    roi: (u32, u32, u32, u32),
    proxy_rgb8: &[u8],
    proxy_dims: (u32, u32),
) -> ([[f32; 2]; 4], [[f32; 2]; 4], bool) {
    let (proxy_w, proxy_h) = proxy_dims;
    if (frame.flags & FRAME_FLAG_HAS_EXTERNAL_QUAD) != 0
        && let Some(ext_disp) = parse_external_quad(&frame.external_quad_uv)
    {
        return (
            ext_disp,
            display_quad_to_sensor_uv(ext_disp, rotation_deg),
            false,
        );
    }

    // Optional ONNX DocSeg quad extraction for platforms without an external detector (e.g. Android).
    #[cfg(not(target_os = "ios"))]
    {
        let vf_rgb = if proxy_w == VF_W && proxy_h == VF_H {
            None
        } else {
            Some(locked.downsample_roi_rgb8(roi, VF_W, VF_H))
        };
        let nn_buf = build_docseg_ycrcb_hp(vf_rgb.as_deref().unwrap_or(proxy_rgb8), VF_W, VF_H);
        if let Ok(Some(ds_out)) = eng.run_cached_docseg(&nn_buf)
            && let Some((_conf, sensor_quad)) = extract_docseg_quad_sensor_uv(&ds_out)
        {
            let disp_quad = sensor_quad_to_display_uv(sensor_quad, rotation_deg);
            return (
                disp_quad,
                display_quad_to_sensor_uv(disp_quad, rotation_deg),
                false,
            );
        }
    }
    #[cfg(target_os = "ios")]
    let _ = (eng, locked, roi, proxy_rgb8, proxy_w, proxy_h, VF_W, VF_H);

    (
        FULL_DISPLAY_QUAD,
        upright_full_frame_quad_sensor_uv(rotation_deg),
        true,
    )
}

fn analyze_still_capture_proxy(
    eng: &MacrodocEngineHandle,
    frame: &MacrodocExternalFrame,
    rotation_deg: RotationDeg,
    locked: &LockedHardwareFrame,
    roi: (u32, u32, u32, u32),
) -> StillProxyAnalysis {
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
    let glare_clipped_ratio = compute_glare_clipped_ratio(&proxy_rgb8, proxy_w, proxy_h);
    let (quad_display_uv, sensor_quad_uv, geometry_fallback) = resolve_still_quad(
        eng,
        frame,
        rotation_deg,
        locked,
        roi,
        &proxy_rgb8,
        (proxy_w, proxy_h),
    );
    StillProxyAnalysis {
        proxy_rgb8,
        proxy_w,
        proxy_h,
        source_barcode,
        quad_display_uv,
        sensor_quad_uv,
        geometry_fallback,
        glare_occluded: glare_clipped_ratio > 0.10,
    }
}

pub(super) fn finalize_still_capture_page(
    eng: &MacrodocEngineHandle,
    batch_session_id: u64,
    frame: &MacrodocExternalFrame,
    rotation_deg: RotationDeg,
    locked: &LockedHardwareFrame,
    roi: (u32, u32, u32, u32),
) -> Result<u64, i32> {
    let (_cx, _cy, active_w, active_h) = roi;
    let StillProxyAnalysis {
        proxy_rgb8,
        proxy_w,
        proxy_h,
        source_barcode,
        quad_display_uv,
        sensor_quad_uv,
        geometry_fallback,
        glare_occluded,
    } = analyze_still_capture_proxy(eng, frame, rotation_deg, locked, roi);

    let sx_max = active_w.saturating_sub(1).max(1) as f32;
    let sy_max = active_h.saturating_sub(1).max(1) as f32;
    let corners_px = [
        [sensor_quad_uv[0][0] * sx_max, sensor_quad_uv[0][1] * sy_max],
        [sensor_quad_uv[1][0] * sx_max, sensor_quad_uv[1][1] * sy_max],
        [sensor_quad_uv[2][0] * sx_max, sensor_quad_uv[2][1] * sy_max],
        [sensor_quad_uv[3][0] * sx_max, sensor_quad_uv[3][1] * sy_max],
    ];
    let (_est_aspect, est_doc_dims) =
        estimate_page_aspect_and_dims(corners_px, active_w, active_h, frame.focal_length_px, None);

    let mut strip_guard = SpoolHandlesGuard::new(&eng.spool);
    let page_source = capture_page_source_from_locked(eng, locked, roi, &mut strip_guard)?;
    let (mesh, solved) =
        eng.solve_planar_mesh_from_sensor_quad(est_doc_dims, [active_w, active_h], sensor_quad_uv)?;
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
            focal_length_px: frame.focal_length_px,
            rotation_deg,
            quad_display_uv,
            geometry_fallback,
            profile_auto_forensic: false,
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
            thumbnail_rgba: Some(Arc::new(thumb_rgba)),
            thumb_w,
            thumb_h,
            source_proxy_rgba: None,
            compare_cache: None,
        },
    );
    *lock_unpoisoned(&eng.active_batch_session_id) = Some(batch_session_id);
    Ok(page_id)
}

/// Applies a user-adjusted 4-corner display-upright quad (`[TL, TR, BL, BR]` in `[0, 1]^2`)
/// onto `page`, converting to sensor coordinates via `page.rotation_deg`.
pub(super) fn apply_user_quad_override_to_page(
    page: &mut StoredPage,
    floats: &[f32],
) -> Result<(), i32> {
    if floats.len() != 8 || floats.iter().any(|f| !f.is_finite()) {
        return Err(-2);
    }
    let display_quad = [
        [floats[0], floats[1]],
        [floats[2], floats[3]],
        [floats[4], floats[5]],
        [floats[6], floats[7]],
    ];
    if !is_valid_display_quad(display_quad, 0.01) {
        return Err(-2);
    }
    let sensor_quad = display_quad_to_sensor_uv(display_quad, page.rotation_deg);
    let sx_max = (page.src_w - 1).max(1) as f32;
    let sy_max = (page.src_h - 1).max(1) as f32;
    let corners_px = [
        [sensor_quad[0][0] * sx_max, sensor_quad[0][1] * sy_max],
        [sensor_quad[1][0] * sx_max, sensor_quad[1][1] * sy_max],
        [sensor_quad[2][0] * sx_max, sensor_quad[2][1] * sy_max],
        [sensor_quad[3][0] * sx_max, sensor_quad[3][1] * sy_max],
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
    page.quad_display_uv = display_quad;
    page.geometry_fallback = false;
    // The hint is relative to the old crop. Without it, export scans the page once.
    page.barcode_hint_bbox_norm = None;
    page.mesh = build_arap_mesh_from_quad(
        page.mesh.rows,
        page.mesh.cols,
        page.doc_w,
        page.doc_h,
        page.src_w,
        page.src_h,
        sensor_quad,
    );
    Ok(())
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

/// Picks the quad of an imported upright image as `(display quad, geometry_fallback)`: the
/// shell's detector quad, then ONNX `DocSeg`, then the full frame flagged as a fallback.
fn resolve_imported_quad(
    eng: &MacrodocEngineHandle,
    proxy_rgb8: &[u8],
    proxy_dims: (u32, u32),
    external_quad_display_uv: Option<[[f32; 2]; 4]>,
) -> ([[f32; 2]; 4], bool) {
    if let Some(q) = external_quad_display_uv
        && is_valid_display_quad(q, 0.01)
    {
        return (q, false);
    }
    #[cfg(not(target_os = "ios"))]
    {
        let (proxy_w, proxy_h) = proxy_dims;
        let vf_rgb = macrodoc_engine::downsample_rgb8_box(proxy_rgb8, proxy_w, proxy_h, VF_W, VF_H);
        let nn_buf = build_docseg_ycrcb_hp(&vf_rgb, VF_W, VF_H);
        if let Ok(Some(ds_out)) = eng.run_cached_docseg(&nn_buf)
            && let Some((_conf, q)) = extract_docseg_quad_sensor_uv(&ds_out)
        {
            return (q, false);
        }
    }
    #[cfg(target_os = "ios")]
    let _ = (eng, proxy_rgb8, proxy_dims, VF_W, VF_H);
    (FULL_DISPLAY_QUAD, true)
}

/// Ingests an EXIF-stripped OS-decoded `RGBA8` image (upright `Deg0`) into the active batch session.
pub(super) fn ingest_imported_rgba8_page(
    eng: &MacrodocEngineHandle,
    batch_session_id: u64,
    rgba8: &[u8],
    width: u32,
    height: u32,
    external_quad_display_uv: Option<[[f32; 2]; 4]>,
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
    let proxy_rgb8 = macrodoc_engine::downsample_rgb8_box(&rgb8, width, height, proxy_w, proxy_h);
    let proxy_luma: Vec<u8> = proxy_rgb8
        .as_chunks::<3>()
        .0
        .iter()
        .map(|px| ((px[0] as u32 * 54 + px[1] as u32 * 183 + px[2] as u32 * 19) >> 8) as u8)
        .collect();
    let source_barcode =
        decode_barcodes_with_consensus(&proxy_luma, proxy_w as usize, proxy_h as usize, None);

    let glare_clipped_ratio = compute_glare_clipped_ratio(&proxy_rgb8, proxy_w, proxy_h);
    let (quad_display_uv, geometry_fallback) = resolve_imported_quad(
        eng,
        &proxy_rgb8,
        (proxy_w, proxy_h),
        external_quad_display_uv,
    );

    let sx_max = width.saturating_sub(1).max(1) as f32;
    let sy_max = height.saturating_sub(1).max(1) as f32;
    let corners_px = quad_display_uv.map(|[u, v]| [u * sx_max, v * sy_max]);
    let (_aspect, [est_w, est_h]) =
        estimate_page_aspect_and_dims(corners_px, width, height, 0.0, None);
    let [doc_w, doc_h] = fit_page_dims(est_w, est_h);

    let mut strip_guard = SpoolHandlesGuard::new(&eng.spool);
    let page_source = capture_rgb8_page_source(eng, rgb8, width, height, &mut strip_guard)?;
    let (mesh, solved) =
        eng.solve_planar_mesh_from_sensor_quad([doc_w, doc_h], [width, height], quad_display_uv)?;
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
            rotation_deg: RotationDeg::Deg0,
            quad_display_uv,
            geometry_fallback,
            profile_auto_forensic: false,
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
            thumbnail_rgba: Some(Arc::new(thumb_rgba)),
            thumb_w,
            thumb_h,
            source_proxy_rgba: None,
            compare_cache: None,
        },
    );
    *lock_unpoisoned(&eng.active_batch_session_id) = Some(batch_session_id);
    Ok(page_id)
}
