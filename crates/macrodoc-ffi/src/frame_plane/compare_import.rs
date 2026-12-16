// SPDX-License-Identifier: MPL-2.0

//! Pre-save pixel-aligned Hold-to-Compare (`A2`) and EXIF-stripped in-app image import (`E1`)
//! C ABI entry points, wrapped in unwind barriers (`AGENTS.md §6`).

use std::sync::Arc;

use macrodoc_engine::page_pipeline::render_aligned_compare_pair_rgba8;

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
        match ingest_imported_rgba8_page(eng, batch_session_id, rgba8, width, height) {
            Ok(page_id) => {
                *out_handle = page_id;
                0
            }
            Err(code) => code,
        }
    })
}
