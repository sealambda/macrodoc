// SPDX-License-Identifier: MPL-2.0

//! Exported C ABI entry points for the frame data plane, wrapped in unwind barriers (`AGENTS.md §6`).

use std::ffi::{CStr, c_char};
use std::fs::File;
use std::io::Write;
use std::os::fd::FromRawFd;
use std::path::PathBuf;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::lock_unpoisoned;

use macrodoc_engine::page_pipeline::{PipelineError, build_page_illumination};
#[cfg(not(target_os = "ios"))]
use macrodoc_engine::sensor_quad_to_display_uv;
use macrodoc_engine::{RotationDeg, recommended_roi_scale};
use macrodoc_imaging::CaptureProfile;
use macrodoc_imaging::arap_solver::{ArapConfig, solve_piecewise_arap};
use macrodoc_imaging::grid_raster::rasterize_displacement_grid;
use macrodoc_ml::DecodedBarcode;
#[cfg(not(target_os = "ios"))]
use macrodoc_ml::build_docseg_ycrcb_hp;
use macrodoc_vault::seal_fd_hpke;

use super::capture::{
    FULL_DISPLAY_QUAD, apply_user_quad_override_to_page, finalize_still_capture_page,
    parse_external_quad,
};
#[cfg(not(target_os = "ios"))]
use super::docseg_quad::extract_docseg_quad_sensor_uv;
use super::export::export_engine_batch;
use super::geometry::{map_camera_roi_bbox_to_doc_norm, render_dewarped_thumbnail_rgba8};
use super::glare::compute_glare_clipped_ratio;
use super::surface::LockedHardwareFrame;
use super::{
    FRAME_FLAG_HAS_EXTERNAL_QUAD, ImuSample, MACRODOC_ERR_INVALID_ARG, MacrodocEngineHandle,
    MacrodocExternalFrame, MacrodocHudTelemetry, MacrodocPixelFormat, PAGE_FLAG_AUTO_FORENSIC,
    PAGE_FLAG_GEOMETRY_FALLBACK, PAGE_FLAG_GLARE_OCCLUDED, VF_H, VF_W, catch_ffi_i32,
    catch_ffi_ptr, catch_ffi_unit, engine_registry,
};

/// # Safety
/// `spool_root_cstr` must be null or point to a valid NUL-terminated UTF-8 path string.
/// Returns null when it is null or empty: the spool must live in the app's own sandbox.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_ptr panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_engine_create(
    spool_root_cstr: *const c_char,
) -> *mut MacrodocEngineHandle {
    catch_ffi_ptr(|| {
        if spool_root_cstr.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: Caller guarantees null-terminated UTF-8/C string pointer.
        let root = unsafe { CStr::from_ptr(spool_root_cstr) }.to_string_lossy();
        if root.is_empty() {
            return ptr::null_mut();
        }
        match MacrodocEngineHandle::new(PathBuf::from(root.as_ref())) {
            Ok(h) => {
                let arc = Arc::new(h);
                let raw = Arc::into_raw(arc.clone()).cast_mut();
                lock_unpoisoned(engine_registry()).insert(raw as usize as u64, arc);
                raw
            }
            Err(_) => ptr::null_mut(),
        }
    })
}

/// # Safety
/// `engine` must be null or a pointer previously returned by `macrodoc_engine_create` and not yet destroyed.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_unit panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_engine_destroy(engine: *mut MacrodocEngineHandle) {
    catch_ffi_unit(|| {
        if !engine.is_null() {
            lock_unpoisoned(engine_registry()).remove(&(engine as usize as u64));
            // SAFETY: Allocated exclusively by `Arc::into_raw` in `macrodoc_engine_create`.
            unsafe { drop(Arc::from_raw(engine)) };
        }
    });
}

/// Single-owner sensor-aware FOV policy exported to iOS and Android shells.
/// Returns `1.5` for high-resolution (`>= 4000 px` short edge) sensors, else `1.0`.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with panic unwind barrier"
)]
#[unsafe(no_mangle)]
pub extern "C" fn macrodoc_frame_plane_recommended_roi_scale(
    max_still_w: u32,
    max_still_h: u32,
) -> f32 {
    std::panic::catch_unwind(|| recommended_roi_scale(max_still_w, max_still_h)).unwrap_or(1.0)
}

// Push high-rate 200-400 Hz IMU sample into bounded ring
/// # Safety
/// `gyro_xyz_rad_s` and `gravity_xyz` must point to 3-element `f32` arrays when non-null.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_unit panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_frame_plane_push_imu_sample(
    engine: *mut MacrodocEngineHandle,
    timestamp_ns: u64,
    gyro_xyz_rad_s: *const f32,
    gravity_xyz: *const f32,
) {
    catch_ffi_unit(|| {
        // SAFETY: Caller passes null or a valid live engine handle from `macrodoc_engine_create`.
        let Some(eng) = (unsafe { engine.as_ref() }) else {
            return;
        };
        if gyro_xyz_rad_s.is_null() || gravity_xyz.is_null() {
            return;
        }
        // SAFETY: Header contracts a fixed 3-element `f32` array when non-null.
        let g = unsafe { std::slice::from_raw_parts(gyro_xyz_rad_s, 3) };
        // SAFETY: Header contracts a fixed 3-element `f32` array when non-null.
        let grav = unsafe { std::slice::from_raw_parts(gravity_xyz, 3) };
        let omega_xy = g[0].hypot(g[1]);
        let g_norm = (grav[0] * grav[0] + grav[1] * grav[1] + grav[2] * grav[2])
            .sqrt()
            .max(1e-5);
        let cos_t = (grav[2].abs() / g_norm).clamp(0.0, 1.0);
        let tilt_deg = cos_t.acos().to_degrees();

        let mut ring = lock_unpoisoned(&eng.imu_ring);
        if ring.len() >= 128 {
            ring.remove(0);
        }
        ring.push(ImuSample {
            timestamp_ns,
            omega_xy,
            gyro_xy: [g[0], g[1]],
            tilt_deg,
        });
    });
}

// Analyze zero-copy 60fps viewfinder frame & apply post-OIS shutter gate.
/// # Safety
/// `engine`, `preview_frame`, and `out_hud` must be non-null aligned pointers for the call.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_i32 panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_frame_plane_analyze_viewfinder(
    engine: *mut MacrodocEngineHandle,
    preview_frame: *const MacrodocExternalFrame,
    out_hud: *mut MacrodocHudTelemetry,
) -> i32 {
    catch_ffi_i32(|| {
        // SAFETY: Caller passes null or a valid live engine handle.
        let Some(eng) = (unsafe { engine.as_ref() }) else {
            return -1;
        };
        // SAFETY: Caller passes null or a valid `MacrodocExternalFrame` for this call.
        let Some(frame) = (unsafe { preview_frame.as_ref() }) else {
            return -1;
        };
        // SAFETY: Caller passes null or a valid writable `MacrodocHudTelemetry` for this call.
        let Some(hud) = (unsafe { out_hud.as_mut() }) else {
            return -1;
        };
        if frame.width == 0 || frame.height == 0 || frame.os_buffer_ptr.is_null() {
            return -2;
        }
        let Some(format) = MacrodocPixelFormat::try_from_raw(frame.format) else {
            return MACRODOC_ERR_INVALID_ARG;
        };
        let Some(_rotation_deg) = RotationDeg::try_from_u32(frame.rotation_deg) else {
            return MACRODOC_ERR_INVALID_ARG;
        };

        // SAFETY: `frame.os_buffer_ptr` is non-null and validated by platform surface lock.
        let Ok(locked) = (unsafe { LockedHardwareFrame::lock(frame, format) }) else {
            return -2;
        };
        let Ok(roi) = locked.resolve_roi(frame) else {
            return -2;
        };
        let preview_rgb = locked.downsample_roi_rgb8(roi, VF_W, VF_H);

        let glare_clipped_ratio = compute_glare_clipped_ratio(&preview_rgb, VF_W, VF_H);

        let (doc_confidence, quad_display_uv) = if (frame.flags & FRAME_FLAG_HAS_EXTERNAL_QUAD) != 0
        {
            match parse_external_quad(&frame.external_quad_uv) {
                Some(q) => (frame.external_doc_confidence.clamp(0.0, 1.0), Some(q)),
                None => (0.0, None),
            }
        } else {
            #[cfg(not(target_os = "ios"))]
            {
                let nn_buf = build_docseg_ycrcb_hp(&preview_rgb, VF_W, VF_H);
                match eng.run_cached_docseg(&nn_buf) {
                    Ok(Some(ds_out)) => match extract_docseg_quad_sensor_uv(&ds_out) {
                        Some((conf, sensor_q)) => (
                            conf,
                            Some(sensor_quad_to_display_uv(sensor_q, _rotation_deg)),
                        ),
                        None => (0.0, None),
                    },
                    Ok(None) => (0.0, None),
                    Err(_) => return -7,
                }
            }
            #[cfg(target_os = "ios")]
            {
                (0.0, None)
            }
        };

        let ring = lock_unpoisoned(&eng.imu_ring);
        let (omega, jerk, tilt) = match ring.as_slice() {
            [.., prev, last] if last.timestamp_ns > prev.timestamp_ns => {
                let dt = ((last.timestamp_ns - prev.timestamp_ns) as f32) * 1e-9;
                let dx = (last.gyro_xy[0] - prev.gyro_xy[0]) / dt.max(1e-5);
                let dy = (last.gyro_xy[1] - prev.gyro_xy[1]) / dt.max(1e-5);
                (last.omega_xy, dx.hypot(dy), last.tilt_deg)
            }
            [.., last] => (last.omega_xy, 0.0, last.tilt_deg),
            [] => (0.0, 0.0, 0.0),
        };

        hud.doc_confidence = doc_confidence;
        hud.glare_clipped_ratio = glare_clipped_ratio;
        hud.post_ois_omega_rad_s = omega;
        hud.angular_accel_rad_s2 = jerk;
        hud.tilt_deg = tilt;
        // Post-OIS shutter gate (`||omega_xy|| < 0.08 rad/s && ||d_omega_xy|| < 1.5 rad/s^2`) + tilt <= 22 deg
        let gate_open = omega < 0.08
            && jerk < 1.5
            && tilt <= 22.0
            && doc_confidence >= 0.45
            && glare_clipped_ratio < 0.25;
        if !gate_open {
            eng.auto_shutter_armed.store(true, Ordering::Relaxed);
        }
        hud.auto_shutter_green = gate_open && eng.auto_shutter_armed.load(Ordering::Relaxed);

        let [tl, tr, bl, br] = quad_display_uv.unwrap_or(FULL_DISPLAY_QUAD);
        for r in 0..12 {
            let v = r as f32 / 11.0;
            for c in 0..16 {
                let u = c as f32 / 15.0;
                let i = (r * 16 + c) * 2;
                let top_x = tl[0] * (1.0 - u) + tr[0] * u;
                let top_y = tl[1] * (1.0 - u) + tr[1] * u;
                let bot_x = bl[0] * (1.0 - u) + br[0] * u;
                let bot_y = bl[1] * (1.0 - u) + br[1] * u;
                hud.mesh_vertices_uv[i] = top_x * (1.0 - v) + bot_x * v;
                hud.mesh_vertices_uv[i + 1] = top_y * (1.0 - v) + bot_y * v;
            }
        }
        0
    })
}

// Submit zero-copy 48-50MP still capture -> MemoryGovernor admission -> encrypted K_spool.
/// # Safety
/// `engine`, `fullres_frame`, and `out_page_handle` must be valid pointers or null.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_i32 panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_frame_plane_submit_still_capture(
    engine: *mut MacrodocEngineHandle,
    batch_session_id: u64,
    fullres_frame: *const MacrodocExternalFrame,
    out_page_handle: *mut u64,
) -> i32 {
    catch_ffi_i32(|| {
        // SAFETY: Caller passes null or a valid live engine handle.
        let Some(eng) = (unsafe { engine.as_ref() }) else {
            return -1;
        };
        // SAFETY: Caller passes null or a valid `MacrodocExternalFrame`.
        let Some(frame) = (unsafe { fullres_frame.as_ref() }) else {
            return -1;
        };
        // SAFETY: Caller passes null or a valid writable `u64` output slot.
        let Some(out_handle) = (unsafe { out_page_handle.as_mut() }) else {
            return -1;
        };
        if frame.os_buffer_ptr.is_null() || frame.width == 0 || frame.height == 0 {
            return -2;
        }
        let req_w = if frame.crop_w > 0 {
            frame.crop_w
        } else {
            frame.width
        };
        let req_h = if frame.crop_h > 0 {
            frame.crop_h
        } else {
            frame.height
        };
        let Some(format) = MacrodocPixelFormat::try_from_raw(frame.format) else {
            return MACRODOC_ERR_INVALID_ARG;
        };
        let Some(rotation_deg) = RotationDeg::try_from_u32(frame.rotation_deg) else {
            return MACRODOC_ERR_INVALID_ARG;
        };
        let bpp_num = match format {
            MacrodocPixelFormat::Nv12FullRange => 3usize,
        };
        let approx_bytes = (req_w as usize)
            .saturating_mul(req_h as usize)
            .saturating_mul(bpp_num)
            / 2;
        if lock_unpoisoned(&eng.governor)
            .admit_phase2_capture(format.to_domain(), 1, approx_bytes)
            .is_err()
        {
            return -3;
        }
        // SAFETY: `frame.os_buffer_ptr` is non-null and validated by platform surface lock.
        let Ok(locked) = (unsafe { LockedHardwareFrame::lock(frame, format) }) else {
            return -2;
        };
        let Ok(roi) = locked.resolve_roi(frame) else {
            return -2;
        };
        match finalize_still_capture_page(eng, batch_session_id, frame, rotation_deg, &locked, roi)
        {
            Ok(page_id) => {
                *out_handle = page_id;
                0
            }
            Err(code) => code,
        }
    })
}

// Reorder buffered pages for `batch_session_id` to match `ordered_page_handles[0..count]`.
/// # Safety
/// `engine` must be valid or null; if `count > 0`, `ordered_page_handles` must point to `count` u64 handles.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_i32 panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_frame_plane_reorder_pages(
    engine: *mut MacrodocEngineHandle,
    batch_session_id: u64,
    ordered_page_handles: *const u64,
    count: usize,
) -> i32 {
    catch_ffi_i32(|| {
        // SAFETY: Caller passes null or a valid live engine handle.
        let Some(eng) = (unsafe { engine.as_ref() }) else {
            return -1;
        };
        if count == 0 {
            return 0;
        }
        if ordered_page_handles.is_null() {
            return -1;
        }
        // SAFETY: Caller guarantees `ordered_page_handles` points to `count` readable `u64` values.
        let handles = unsafe { std::slice::from_raw_parts(ordered_page_handles, count) };
        let mut pages = lock_unpoisoned(&eng.pages);
        for (idx, &handle) in handles.iter().enumerate() {
            if let Some(page) = pages.get_mut(&handle)
                && page.batch_session_id == batch_session_id
            {
                page.order_index = idx as u64;
            }
        }
        0
    })
}

// Query still-capture quality flags for `page_handle` (bitmask of `PAGE_FLAG_*`).
/// # Safety
/// `engine` and `out_flags` must be valid non-null pointers.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_i32 panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_frame_plane_get_page_flags(
    engine: *mut MacrodocEngineHandle,
    page_handle: u64,
    out_flags: *mut u32,
) -> i32 {
    catch_ffi_i32(|| {
        // SAFETY: Caller passes null or a valid live engine handle.
        let Some(eng) = (unsafe { engine.as_ref() }) else {
            return -1;
        };
        // SAFETY: Caller passes null or a valid writable `u32` output slot.
        let Some(out) = (unsafe { out_flags.as_mut() }) else {
            return -1;
        };
        let pages = lock_unpoisoned(&eng.pages);
        let Some(page) = pages.get(&page_handle) else {
            return -4;
        };
        let mut flags = 0u32;
        if page.glare_occluded {
            flags |= PAGE_FLAG_GLARE_OCCLUDED;
        }
        if page.geometry_fallback {
            flags |= PAGE_FLAG_GEOMETRY_FALLBACK;
        }
        if page.profile_auto_forensic {
            flags |= PAGE_FLAG_AUTO_FORENSIC;
        }
        *out = flags;
        0
    })
}

// Attach an OS-detected barcode ROI hint (normalized top-left [x0, y0, x1, y1] in camera ROI space)
// to a captured page so export runs bounded ROI verification instead of full-page scanning.
/// # Safety
/// `engine`, `symbology_cstr`, `payload_cstr`, and `bbox_norm_4` must be valid non-null pointers.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_i32 panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_frame_plane_set_page_barcode_hint(
    engine: *mut MacrodocEngineHandle,
    page_handle: u64,
    symbology_cstr: *const c_char,
    payload_cstr: *const c_char,
    has_mandatory_checksum: bool,
    bbox_norm_4: *const f32,
) -> i32 {
    catch_ffi_i32(|| {
        // SAFETY: Caller passes null or a valid live engine handle.
        let Some(eng) = (unsafe { engine.as_ref() }) else {
            return -1;
        };
        if symbology_cstr.is_null() || payload_cstr.is_null() || bbox_norm_4.is_null() {
            return MACRODOC_ERR_INVALID_ARG;
        }
        // SAFETY: Caller guarantees `symbology_cstr` is a valid NUL-terminated C string.
        let Ok(symbology) = unsafe { CStr::from_ptr(symbology_cstr) }.to_str() else {
            return MACRODOC_ERR_INVALID_ARG;
        };
        // SAFETY: Caller guarantees `payload_cstr` is a valid NUL-terminated C string.
        let Ok(payload) = unsafe { CStr::from_ptr(payload_cstr) }.to_str() else {
            return MACRODOC_ERR_INVALID_ARG;
        };
        if payload.is_empty() {
            return MACRODOC_ERR_INVALID_ARG;
        }
        // SAFETY: Header contracts `bbox_norm_4` points to 4 readable `f32` values.
        let bbox_slice = unsafe { std::slice::from_raw_parts(bbox_norm_4, 4) };
        if bbox_slice.iter().any(|v| !v.is_finite()) {
            return MACRODOC_ERR_INVALID_ARG;
        }
        let cam_bbox = [bbox_slice[0], bbox_slice[1], bbox_slice[2], bbox_slice[3]];
        let mut pages = lock_unpoisoned(&eng.pages);
        let Some(page) = pages.get_mut(&page_handle) else {
            return -4;
        };
        let doc_bbox =
            map_camera_roi_bbox_to_doc_norm(&page.grid, page.src_w, page.src_h, cam_bbox);
        page.barcode_hint_bbox_norm = Some(doc_bbox);
        if page.source_barcode.is_none() {
            page.source_barcode = Some(DecodedBarcode {
                symbology: symbology.to_owned(),
                raw_payload: payload.to_owned(),
                raw_bytes: None,
                has_mandatory_checksum,
                parity_verified: has_mandatory_checksum,
                scanline_agreement_count: u32::from(has_mandatory_checksum),
            });
        }
        0
    })
}

// Clear all buffered pages and VolatileSpool strips for `batch_session_id`.
/// # Safety
/// `engine` must be valid or null.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_i32 panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_frame_plane_clear_batch(
    engine: *mut MacrodocEngineHandle,
    batch_session_id: u64,
) -> i32 {
    catch_ffi_i32(|| {
        // SAFETY: Caller passes null or a valid live engine handle.
        let Some(eng) = (unsafe { engine.as_ref() }) else {
            return -1;
        };
        eng.clear_batch_internal(batch_session_id);
        0
    })
}

// Non-destructive interactive re-dewarp / Profile A <-> B switch while spool is open.
/// # Safety
/// `engine` must be valid and if `user_control_override_uv` is non-null it must contain `vertex_count * 2` floats.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_i32 panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_frame_plane_redewarp_page(
    engine: *mut MacrodocEngineHandle,
    page_handle: u64,
    user_control_override_uv: *const f32,
    vertex_count: usize,
    profile_mode: u32,
) -> i32 {
    catch_ffi_i32(|| {
        // SAFETY: Caller passes null or a valid live engine handle.
        let Some(eng) = (unsafe { engine.as_ref() }) else {
            return -1;
        };
        if vertex_count > 0 && user_control_override_uv.is_null() {
            return -2;
        }

        let mut pages = lock_unpoisoned(&eng.pages);
        let Some(page) = pages.get_mut(&page_handle) else {
            return -2;
        };
        page.profile = if profile_mode == 1 {
            CaptureProfile::ProfileBForensic
        } else {
            CaptureProfile::ProfileAMrc
        };

        if vertex_count == 0 {
            // Profile toggle ONLY: never re-solve or corrupt geometry.
            let (thumb_rgba, thumb_w, thumb_h) = render_dewarped_thumbnail_rgba8(
                &page.proxy_rgb8,
                [page.proxy_w, page.proxy_h],
                [page.src_w, page.src_h],
                &page.grid,
                &page.illum,
                page.profile,
            );
            page.thumbnail_rgba = Some(Arc::new(thumb_rgba));
            page.thumb_w = thumb_w;
            page.thumb_h = thumb_h;
            page.compare_cache = None;
            return 0;
        }

        if vertex_count != 4 || user_control_override_uv.is_null() {
            return -2;
        }
        // SAFETY: Header contracts `4 * 2 = 8` floats when `vertex_count == 4` and non-null.
        let floats = unsafe { std::slice::from_raw_parts(user_control_override_uv, 8) };
        if let Err(code) = apply_user_quad_override_to_page(page, floats) {
            return code;
        }
        let Ok(solved) = solve_piecewise_arap(&page.mesh, ArapConfig::default()) else {
            return -6;
        };
        let (grid_w, grid_h) = if page.doc_h >= page.doc_w {
            (384, 512)
        } else {
            (512, 384)
        };
        let (grid, stats) = rasterize_displacement_grid(
            &solved,
            &page.mesh,
            [grid_w, grid_h],
            [page.doc_w, page.doc_h],
            ArapConfig::default().min_det_j,
        );
        page.min_det_j = solved.min_det_j.min(stats.min_dense_det_j);
        page.boundary_simple = solved.boundary_simple && stats.dense_boundary_simple;
        let illum = build_page_illumination(
            &page.proxy_rgb8,
            page.proxy_w,
            page.proxy_h,
            page.src_w,
            page.src_h,
            &grid,
        );
        let (thumb_rgba, thumb_w, thumb_h) = render_dewarped_thumbnail_rgba8(
            &page.proxy_rgb8,
            [page.proxy_w, page.proxy_h],
            [page.src_w, page.src_h],
            &grid,
            &illum,
            page.profile,
        );
        page.grid = Arc::new(grid);
        page.illum = Arc::new(illum);
        page.thumbnail_rgba = Some(Arc::new(thumb_rgba));
        page.thumb_w = thumb_w;
        page.thumb_h = thumb_h;
        page.compare_cache = None;
        0
    })
}

// Zero-copy map page RGBA8 preview thumbnail pointer into transient buffer.
/// # Safety
/// Output pointers must be non-null; the mapped pointer remains valid until `release_page_thumbnail`,
/// even if `clear_batch` or `redewarp_page` runs concurrently on another thread.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_i32 panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_frame_plane_map_page_thumbnail_rgba8(
    engine: *mut MacrodocEngineHandle,
    page_handle: u64,
    out_rgba_ptr: *mut *const u8,
    out_w: *mut u32,
    out_h: *mut u32,
) -> i32 {
    catch_ffi_i32(|| {
        // SAFETY: Caller passes null or a valid live engine handle.
        let Some(eng) = (unsafe { engine.as_ref() }) else {
            return -1;
        };
        // SAFETY: Caller passes null or a valid writable pointer output slot.
        let Some(ptr_slot) = (unsafe { out_rgba_ptr.as_mut() }) else {
            return -1;
        };
        // SAFETY: Caller passes null or a valid writable width output slot.
        let Some(w_slot) = (unsafe { out_w.as_mut() }) else {
            return -1;
        };
        // SAFETY: Caller passes null or a valid writable height output slot.
        let Some(h_slot) = (unsafe { out_h.as_mut() }) else {
            return -1;
        };
        let (pinned, tw, th) = {
            let mut pages = lock_unpoisoned(&eng.pages);
            let Some(page) = pages.get_mut(&page_handle) else {
                return -2;
            };
            let arc = if let Some(existing) = page.thumbnail_rgba.as_ref() {
                Arc::clone(existing)
            } else {
                let (thumb_rgba, thumb_w, thumb_h) = render_dewarped_thumbnail_rgba8(
                    &page.proxy_rgb8,
                    [page.proxy_w, page.proxy_h],
                    [page.src_w, page.src_h],
                    &page.grid,
                    &page.illum,
                    page.profile,
                );
                let new_arc = Arc::new(thumb_rgba);
                page.thumbnail_rgba = Some(Arc::clone(&new_arc));
                page.thumb_w = thumb_w;
                page.thumb_h = thumb_h;
                new_arc
            };
            (arc, page.thumb_w, page.thumb_h)
        };
        let raw_ptr = pinned.as_ptr();
        lock_unpoisoned(&eng.mapped_thumbnails).insert(page_handle, pinned);
        *ptr_slot = raw_ptr;
        *w_slot = tw;
        *h_slot = th;
        0
    })
}

// Release mapped thumbnail buffer cleanly.
/// # Safety
/// `engine` must be valid or null.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_i32 panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_frame_plane_release_page_thumbnail(
    engine: *mut MacrodocEngineHandle,
    page_handle: u64,
) -> i32 {
    catch_ffi_i32(|| {
        // SAFETY: Caller passes null or a valid live engine handle.
        let Some(eng) = (unsafe { engine.as_ref() }) else {
            return -1;
        };
        let was_mapped = lock_unpoisoned(&eng.mapped_thumbnails)
            .remove(&page_handle)
            .is_some();
        let mut pages = lock_unpoisoned(&eng.pages);
        if let Some(page) = pages.get_mut(&page_handle) {
            page.thumbnail_rgba = None;
            0
        } else if was_mapped {
            0
        } else {
            -2
        }
    })
}

// Zero-copy POSIX FD Share-Extension HPKE ingress seal (`<= 28 MiB` RSS target).
/// # Safety
/// `source_fd` and `dest_hpke_fd` must be valid open file descriptors; `pk_ingress_32` must point to 32 bytes.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_i32 panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_frame_plane_seal_import_fd_hpke(
    source_fd: i32,
    pk_ingress_32: *const u8,
    dest_hpke_fd: i32,
) -> i32 {
    catch_ffi_i32(|| {
        if source_fd < 0 || dest_hpke_fd < 0 || pk_ingress_32.is_null() {
            return -1;
        }
        // SAFETY: `source_fd` was checked non-negative; `dup` duplicates it without closing caller's FD.
        let dup_src = unsafe { libc::dup(source_fd) };
        // SAFETY: `dest_hpke_fd` was checked non-negative; `dup` duplicates it without closing caller's FD.
        let dup_dst = unsafe { libc::dup(dest_hpke_fd) };
        if dup_src < 0 || dup_dst < 0 {
            if dup_src >= 0 {
                // SAFETY: `dup_src` is a newly duplicated FD owned exclusively by this call.
                unsafe { libc::close(dup_src) };
            }
            if dup_dst >= 0 {
                // SAFETY: `dup_dst` is a newly duplicated FD owned exclusively by this call.
                unsafe { libc::close(dup_dst) };
            }
            return -2;
        }

        // SAFETY: `dup_src` is a newly `dup()`ed open file descriptor owned exclusively by `src_file`.
        let mut src_file = unsafe { File::from_raw_fd(dup_src) };
        // SAFETY: `dup_dst` is a newly `dup()`ed open file descriptor owned exclusively by `dst_file`.
        let mut dst_file = unsafe { File::from_raw_fd(dup_dst) };
        // SAFETY: Header contracts `pk_ingress_32` points to 32 readable bytes.
        let pk_slice = unsafe { std::slice::from_raw_parts(pk_ingress_32, 32) };
        let mut pk = [0u8; 32];
        pk.copy_from_slice(pk_slice);

        match seal_fd_hpke(&mut src_file, &pk, &mut dst_file) {
            Ok(_) => 0,
            Err(_) => -4,
        }
    })
}

// Zero-copy POSIX FD active-batch PDF/A-3u streaming export.
/// # Safety
/// `engine` must be valid, `doc_ulid_cstr` NUL-terminated UTF-8, and `dest_fd` a valid writable file descriptor.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_i32 panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_frame_plane_export_active_batch_pdf_to_fd(
    engine: *mut MacrodocEngineHandle,
    doc_ulid_cstr: *const c_char,
    dest_fd: i32,
) -> i32 {
    catch_ffi_i32(|| {
        // SAFETY: Caller passes null or a valid live engine handle.
        let Some(eng) = (unsafe { engine.as_ref() }) else {
            return -1;
        };
        if doc_ulid_cstr.is_null() || dest_fd < 0 {
            return -1;
        }
        // SAFETY: `dest_fd` was checked non-negative; `dup` duplicates it without closing caller's FD.
        let dup_dst = unsafe { libc::dup(dest_fd) };
        if dup_dst < 0 {
            return -2;
        }
        // SAFETY: `dup_dst` is a newly `dup()`ed open FD owned exclusively by `dst_file`.
        let mut dst_file = unsafe { File::from_raw_fd(dup_dst) };
        // SAFETY: Caller guarantees `doc_ulid_cstr` is a valid NUL-terminated C string.
        let title = unsafe { CStr::from_ptr(doc_ulid_cstr) }.to_string_lossy();

        let out = match export_engine_batch(eng, title.as_ref(), None, None) {
            Ok(out) => out,
            Err(PipelineError::EmptyPages | PipelineError::InvalidPixels) => return -2,
            Err(PipelineError::Governor(_)) => return -3,
            Err(PipelineError::Spool(_)) => return -4,
            Err(PipelineError::Pdf(_)) => return -5,
            Err(PipelineError::Arap(_)) => return -6,
            Err(PipelineError::Ocr(_)) => return -7,
        };

        match dst_file
            .write_all(&out.pdf_bytes)
            .and_then(|_| dst_file.sync_data())
        {
            Ok(()) => 0,
            Err(_) => -6,
        }
    })
}

// Notify OS memory/thermal pressure to MemoryGovernor
/// # Safety
/// `engine` must be valid or null.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_unit panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_frame_plane_notify_system_pressure(
    engine: *mut MacrodocEngineHandle,
    os_avail_bytes: u64,
    thermal_tier: u32,
) {
    catch_ffi_unit(|| {
        // SAFETY: Caller passes null or a valid live engine handle.
        if let Some(eng) = unsafe { engine.as_ref() } {
            lock_unpoisoned(&eng.governor).update_system_pressure(os_avail_bytes, thermal_tier);
        }
    });
}
