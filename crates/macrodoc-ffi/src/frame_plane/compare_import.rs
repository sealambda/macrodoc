// SPDX-License-Identifier: MPL-2.0

//! Pre-save pixel-aligned Hold-to-Compare (`A2`) and EXIF-stripped in-app image import (`E1`)
//! C ABI entry points, wrapped in unwind barriers (`AGENTS.md §6`).

use std::sync::Arc;

use macrodoc_engine::page_pipeline::render_aligned_compare_pair_rgba8;
use macrodoc_engine::rotate_rgb8_to_display_rgba8;

use crate::lock_unpoisoned;

use super::capture::ingest_imported_rgba8_page;
use super::{MacrodocEngineHandle, catch_ffi_i32};

const COMPARE_MAX_DIM: u32 = 1024;

/// Maps the pixel-aligned Before (`show_original == true`) or After (`false`) `RGBA8` preview
/// sampled through the page's exact `BackwardDisplacementGrid` across all `PageSource` variants
/// (resident NV12, spooled NV12 strips, resident RGB8, and spooled RGB8 strips).
///
/// # Safety
/// Output pointers must be non-null; the mapped pointer stays pinned until
/// `macrodoc_frame_plane_release_page_compare` is called.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_i32 panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_frame_plane_map_page_compare_rgba8(
    engine: *mut MacrodocEngineHandle,
    page_handle: u64,
    show_original: bool,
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

        let cached_or_inputs = {
            let pages = lock_unpoisoned(&eng.pages);
            let Some(page) = pages.get(&page_handle) else {
                return -2;
            };
            if let Some((ref before, ref after, cw, ch)) = page.compare_cache {
                Ok((Arc::clone(before), Arc::clone(after), cw, ch))
            } else {
                Err((
                    page.source.clone(),
                    [page.src_w, page.src_h],
                    Arc::clone(&page.grid),
                    Arc::clone(&page.illum),
                    page.profile,
                ))
            }
        };

        let (before_arc, after_arc, cw, ch) = match cached_or_inputs {
            Ok(hit) => hit,
            Err((source, src_dims, grid, illum, profile)) => {
                let Ok((before, after, cw, ch)) = render_aligned_compare_pair_rgba8(
                    &eng.spool,
                    &source,
                    src_dims,
                    &grid,
                    &illum,
                    profile,
                    COMPARE_MAX_DIM,
                ) else {
                    return -4;
                };
                let b_arc = Arc::new(before);
                let a_arc = Arc::new(after);
                if let Some(page) = lock_unpoisoned(&eng.pages).get_mut(&page_handle) {
                    page.compare_cache = Some((Arc::clone(&b_arc), Arc::clone(&a_arc), cw, ch));
                }
                (b_arc, a_arc, cw, ch)
            }
        };

        let selected_ptr = if show_original {
            before_arc.as_ptr()
        } else {
            after_arc.as_ptr()
        };
        lock_unpoisoned(&eng.mapped_compare).insert(page_handle, (before_arc, after_arc));
        *ptr_slot = selected_ptr;
        *w_slot = cw;
        *h_slot = ch;
        0
    })
}

/// Releases a pinned Hold-to-Compare buffer pair for `page_handle`.
///
/// # Safety
/// `engine` must be valid or null.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_i32 panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_frame_plane_release_page_compare(
    engine: *mut MacrodocEngineHandle,
    page_handle: u64,
) -> i32 {
    catch_ffi_i32(|| {
        // SAFETY: Caller passes null or a valid live engine handle.
        let Some(eng) = (unsafe { engine.as_ref() }) else {
            return -1;
        };
        let was_mapped = lock_unpoisoned(&eng.mapped_compare)
            .remove(&page_handle)
            .is_some();
        let mut pages = lock_unpoisoned(&eng.pages);
        if let Some(page) = pages.get_mut(&page_handle) {
            page.compare_cache = None;
            0
        } else if was_mapped {
            0
        } else {
            -2
        }
    })
}

/// Ingests an EXIF-stripped OS-decoded `RGBA8` image into the active capture batch session.
///
/// # Safety
/// `engine` and `out_page_handle` must be valid non-null pointers; `rgba8_ptr` must point to
/// `width * height * 4` readable bytes.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_i32 panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_frame_plane_ingest_imported_rgba8(
    engine: *mut MacrodocEngineHandle,
    batch_session_id: u64,
    rgba8_ptr: *const u8,
    width: u32,
    height: u32,
    external_quad_display_uv_8: *const f32,
    out_page_handle: *mut u64,
) -> i32 {
    catch_ffi_i32(|| {
        // SAFETY: Caller passes null or a valid live engine handle.
        let Some(eng) = (unsafe { engine.as_ref() }) else {
            return -1;
        };
        // SAFETY: Caller passes null or a valid writable `u64` output slot.
        let Some(out_handle) = (unsafe { out_page_handle.as_mut() }) else {
            return -1;
        };
        if rgba8_ptr.is_null() || width == 0 || height == 0 {
            return -2;
        }
        let Some(byte_len) = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
        else {
            return -2;
        };
        // SAFETY: Header contracts `rgba8_ptr` points to `width * height * 4` readable bytes.
        let rgba8 = unsafe { std::slice::from_raw_parts(rgba8_ptr, byte_len) };
        let external_quad = if !external_quad_display_uv_8.is_null() {
            // SAFETY: Header contracts `external_quad_display_uv_8` points to 8 readable floats when non-null.
            let q = unsafe { std::slice::from_raw_parts(external_quad_display_uv_8, 8) };
            Some([[q[0], q[1]], [q[2], q[3]], [q[4], q[5]], [q[6], q[7]]])
        } else {
            None
        };
        match ingest_imported_rgba8_page(eng, batch_session_id, rgba8, width, height, external_quad)
        {
            Ok(page_id) => {
                *out_handle = page_id;
                0
            }
            Err(code) => code,
        }
    })
}

/// Queries the current display-upright 4-corner quad `[TL, TR, BL, BR]` and whether the page
/// is cropped (false when captured via uncropped fallback).
///
/// # Safety
/// `engine`, `out_quad_display_uv_8`, and `out_is_cropped` must be valid non-null pointers.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_i32 panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_frame_plane_get_page_quad_uv(
    engine: *mut MacrodocEngineHandle,
    page_handle: u64,
    out_quad_display_uv_8: *mut f32,
    out_is_cropped: *mut bool,
) -> i32 {
    catch_ffi_i32(|| {
        // SAFETY: Caller passes null or a valid live engine handle.
        let Some(eng) = (unsafe { engine.as_ref() }) else {
            return -1;
        };
        if out_quad_display_uv_8.is_null() {
            return -1;
        }
        // SAFETY: Caller passes null or a valid writable `bool` output slot.
        let Some(cropped_slot) = (unsafe { out_is_cropped.as_mut() }) else {
            return -1;
        };
        let pages = lock_unpoisoned(&eng.pages);
        let Some(page) = pages.get(&page_handle) else {
            return -4;
        };
        let [tl, tr, bl, br] = page.quad_display_uv;
        let flat = [tl[0], tl[1], tr[0], tr[1], bl[0], bl[1], br[0], br[1]];
        // SAFETY: Header contracts `out_quad_display_uv_8` points to 8 writable floats.
        let dst = unsafe { std::slice::from_raw_parts_mut(out_quad_display_uv_8, 8) };
        dst.copy_from_slice(&flat);
        *cropped_slot = !page.geometry_fallback;
        0
    })
}

/// Maps the upright uncropped source proxy `RGBA8` for the interactive 4-corner Batch Review editor.
///
/// # Safety
/// Output pointers must be non-null; the mapped pointer stays pinned until
/// `macrodoc_frame_plane_release_page_source_proxy` is called.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_i32 panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_frame_plane_map_page_source_proxy_rgba8(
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
        let (pinned, pw, ph) = {
            let mut pages = lock_unpoisoned(&eng.pages);
            let Some(page) = pages.get_mut(&page_handle) else {
                return -2;
            };
            if let Some((ref arc, w, h)) = page.source_proxy_rgba {
                (Arc::clone(arc), w, h)
            } else {
                let (rgba, w, h) = rotate_rgb8_to_display_rgba8(
                    &page.proxy_rgb8,
                    page.proxy_w,
                    page.proxy_h,
                    page.rotation_deg,
                );
                if w == 0 || h == 0 {
                    return -4;
                }
                let arc = Arc::new(rgba);
                page.source_proxy_rgba = Some((Arc::clone(&arc), w, h));
                (arc, w, h)
            }
        };
        let raw_ptr = pinned.as_ptr();
        lock_unpoisoned(&eng.mapped_source_proxies).insert(page_handle, pinned);
        *ptr_slot = raw_ptr;
        *w_slot = pw;
        *h_slot = ph;
        0
    })
}

/// Releases a pinned upright source proxy buffer for `page_handle`.
///
/// # Safety
/// `engine` must be valid or null.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_i32 panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_frame_plane_release_page_source_proxy(
    engine: *mut MacrodocEngineHandle,
    page_handle: u64,
) -> i32 {
    catch_ffi_i32(|| {
        // SAFETY: Caller passes null or a valid live engine handle.
        let Some(eng) = (unsafe { engine.as_ref() }) else {
            return -1;
        };
        let was_mapped = lock_unpoisoned(&eng.mapped_source_proxies)
            .remove(&page_handle)
            .is_some();
        let mut pages = lock_unpoisoned(&eng.pages);
        if let Some(page) = pages.get_mut(&page_handle) {
            page.source_proxy_rgba = None;
            0
        } else if was_mapped {
            0
        } else {
            -2
        }
    })
}
