// SPDX-License-Identifier: MPL-2.0

//! Vault data-plane C ABI (`D1` RAM-first viewing, `D2` lossless `3u -> 2u` clean-share FD
//! streaming, and encrypted WebP thumbnail caching). No plaintext outlives the call that reads it.

use std::ffi::{CStr, c_char, c_void};
use std::fs::File;
use std::io::Write;
use std::os::fd::FromRawFd;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use macrodoc_engine::VaultOpError;
use macrodoc_engine::pdf_scrub::PdfScrubMode;
use macrodoc_engine::vault_ops::{read_vault_page_preview_webp, read_vault_pdf_bytes};
use macrodoc_vault::curation::store_page_preview_webp;
use macrodoc_vault::{
    CasStore, encode_webp_preview_lossless, open_vault_db, volatile_zeroize_and_verify,
};
use zeroize::Zeroizing;

use crate::control_vault::{copy_unlocked_db_cas_keys, is_vault_unlocked};
use crate::normalize_root_path;

use super::catch_ffi_i32;

const ERR_INVALID_ARG: i32 = -2;
const ERR_NOT_FOUND: i32 = -3;
const ERR_IO_OR_CRYPTO: i32 = -4;
const ERR_VAULT_LOCKED: i32 = -5;

/// Receives decrypted bytes that are valid only during the call.
pub type MacrodocBytesSink = unsafe extern "C" fn(*mut c_void, *const u8, usize);

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(1_765_411_200_000)
}

/// # Safety
/// `ptr` must be null or point to a valid NUL-terminated C string.
#[expect(
    unsafe_code,
    reason = "Reads validated non-null NUL-terminated C string"
)]
unsafe fn parse_cstr_nonempty(ptr: *const c_char) -> Result<String, i32> {
    if ptr.is_null() {
        return Err(ERR_INVALID_ARG);
    }
    // SAFETY: Caller contract guarantees `ptr` points to a valid NUL-terminated C string.
    let s = unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .map_err(|_| ERR_INVALID_ARG)?
        .trim();
    if s.is_empty() {
        return Err(ERR_INVALID_ARG);
    }
    Ok(s.to_owned())
}

/// Runs `read` with the vault keys. A lock during the read makes this fail and drops the result. A
/// lock right after the check can still let the bytes through, so the app wipes its copy on lock.
pub(crate) fn read_while_unlocked<T>(
    vault_root: &str,
    read: impl FnOnce(&Path, &[u8; 32], &[u8; 32]) -> Result<T, VaultOpError>,
) -> Result<T, i32> {
    let root = normalize_root_path(vault_root).map_err(|_| ERR_INVALID_ARG)?;
    let (mut k_db, mut k_cas) = copy_unlocked_db_cas_keys(&root).ok_or(ERR_VAULT_LOCKED)?;
    let res = read(&root, &k_db, &k_cas);
    let _ = volatile_zeroize_and_verify(&mut k_db);
    let _ = volatile_zeroize_and_verify(&mut k_cas);
    if !is_vault_unlocked(&root) {
        return Err(ERR_VAULT_LOCKED);
    }
    res.map_err(|e| match e {
        VaultOpError::InvalidIdentifier(_) => ERR_NOT_FOUND,
        VaultOpError::VaultLocked => ERR_VAULT_LOCKED,
        _ => ERR_IO_OR_CRYPTO,
    })
}

pub(crate) fn read_unlocked_vault_pdf_bytes(
    vault_root: &str,
    doc_id: &str,
    scrub_mode: PdfScrubMode,
) -> Result<Zeroizing<Vec<u8>>, i32> {
    read_while_unlocked(vault_root, |root, k_db, k_cas| {
        read_vault_pdf_bytes(root, k_db, k_cas, doc_id, scrub_mode).map(|(bytes, _origin)| bytes)
    })
}

pub(crate) fn read_unlocked_vault_preview_webp(
    vault_root: &str,
    doc_id: &str,
    page_num: u32,
) -> Result<Zeroizing<Vec<u8>>, i32> {
    if page_num == 0 {
        return Err(ERR_INVALID_ARG);
    }
    read_while_unlocked(vault_root, |root, k_db, k_cas| {
        read_vault_page_preview_webp(root, k_db, k_cas, doc_id, page_num)
    })?
    .ok_or(ERR_NOT_FOUND)
}

pub(crate) fn store_unlocked_vault_preview_rgba8(
    vault_root: &str,
    doc_id: &str,
    page_num: u32,
    rgba8: &[u8],
    width: u32,
    height: u32,
) -> Result<(), i32> {
    if page_num == 0 || width == 0 || height == 0 || width > 2048 || height > 2048 {
        return Err(ERR_INVALID_ARG);
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or(ERR_INVALID_ARG)?;
    if rgba8.len() != expected {
        return Err(ERR_INVALID_ARG);
    }
    let mut rgb8 = Vec::with_capacity((width as usize) * (height as usize) * 3);
    for px in rgba8.as_chunks::<4>().0 {
        rgb8.push(px[0]);
        rgb8.push(px[1]);
        rgb8.push(px[2]);
    }
    let webp = encode_webp_preview_lossless(&rgb8, width, height).map_err(|_| ERR_IO_OR_CRYPTO)?;
    let root = normalize_root_path(vault_root).map_err(|_| ERR_INVALID_ARG)?;
    let (mut k_db, mut k_cas) = copy_unlocked_db_cas_keys(&root).ok_or(ERR_VAULT_LOCKED)?;
    let store_res = (|| -> Result<(), i32> {
        let mut conn =
            open_vault_db(&root.join("db/macrodoc.sqlite"), &k_db).map_err(|_| ERR_IO_OR_CRYPTO)?;
        let cas = CasStore::new(&root).map_err(|_| ERR_IO_OR_CRYPTO)?;
        store_page_preview_webp(
            &mut conn,
            &cas,
            &k_cas,
            doc_id,
            page_num,
            &webp,
            now_unix_ms(),
        )
        .map_err(|_| ERR_IO_OR_CRYPTO)?;
        Ok(())
    })();
    let _ = volatile_zeroize_and_verify(&mut k_db);
    let _ = volatile_zeroize_and_verify(&mut k_cas);
    store_res
}

/// Decrypts a vault PDF, lends the bytes to `sink` once on this thread, and wipes them (`D1`).
///
/// # Safety
/// `vault_root_cstr` and `doc_id_cstr` must be valid NUL-terminated UTF-8 strings. `sink` must
/// accept `context`, must not keep the byte pointer, and must not unwind.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_i32 panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_vault_read_pdf_bytes(
    vault_root_cstr: *const c_char,
    doc_id_cstr: *const c_char,
    context: *mut c_void,
    sink: Option<MacrodocBytesSink>,
) -> i32 {
    catch_ffi_i32(|| {
        let Some(sink) = sink else {
            return ERR_INVALID_ARG;
        };
        // SAFETY: Caller passes valid NUL-terminated UTF-8 C strings when non-null.
        let Ok(vault_root) = (unsafe { parse_cstr_nonempty(vault_root_cstr) }) else {
            return ERR_INVALID_ARG;
        };
        // SAFETY: Caller passes valid NUL-terminated UTF-8 C strings when non-null.
        let Ok(doc_id) = (unsafe { parse_cstr_nonempty(doc_id_cstr) }) else {
            return ERR_INVALID_ARG;
        };
        let mode = PdfScrubMode::OriginalVerbatim;
        let bytes = match read_unlocked_vault_pdf_bytes(&vault_root, &doc_id, mode) {
            Ok(bytes) => bytes,
            Err(code) => return code,
        };
        // SAFETY: `bytes` outlives the call, and the caller contracts `sink` accepts `context`.
        unsafe { sink(context, bytes.as_ptr(), bytes.len()) };
        0
    })
}

/// Streams a decrypted vault PDF to `dest_fd`. When `scrub_mode == 1` (`CleanShare2u`),
/// Macrodoc scans (`origin = scan | import_image`) are losslessly scrubbed `PDF/A-3u -> PDF/A-2u`
/// with zero `/AF` or identifying metadata; third-party imported PDFs are written verbatim.
///
/// # Safety
/// `vault_root_cstr` and `doc_id_cstr` must be valid NUL-terminated UTF-8 strings and `dest_fd`
/// must be an open writable file descriptor (not closed by this call).
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_i32 panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_vault_stream_pdf_to_fd(
    vault_root_cstr: *const c_char,
    doc_id_cstr: *const c_char,
    dest_fd: i32,
    scrub_mode: u32,
) -> i32 {
    catch_ffi_i32(|| {
        if dest_fd < 0 {
            return ERR_INVALID_ARG;
        }
        let mode = match scrub_mode {
            0 => PdfScrubMode::OriginalVerbatim,
            1 => PdfScrubMode::CleanShare2u,
            _ => return ERR_INVALID_ARG,
        };
        // SAFETY: Caller passes valid NUL-terminated UTF-8 C strings when non-null.
        let Ok(vault_root) = (unsafe { parse_cstr_nonempty(vault_root_cstr) }) else {
            return ERR_INVALID_ARG;
        };
        // SAFETY: Caller passes valid NUL-terminated UTF-8 C strings when non-null.
        let Ok(doc_id) = (unsafe { parse_cstr_nonempty(doc_id_cstr) }) else {
            return ERR_INVALID_ARG;
        };
        let bytes = match read_unlocked_vault_pdf_bytes(&vault_root, &doc_id, mode) {
            Ok(v) => v,
            Err(code) => return code,
        };
        // SAFETY: `dest_fd` is non-negative; `dup` duplicates it without closing caller's FD.
        let dup_dst = unsafe { libc::dup(dest_fd) };
        if dup_dst < 0 {
            return ERR_INVALID_ARG;
        }
        // SAFETY: `dup_dst` is a freshly duplicated FD owned exclusively by `dst_file`.
        let mut dst_file = unsafe { File::from_raw_fd(dup_dst) };
        if dst_file.write_all(&bytes).is_err() {
            return ERR_IO_OR_CRYPTO;
        }
        // Best-effort sync (pipes / memfds may return EINVAL on fsync).
        dst_file.sync_data().ok();
        0
    })
}

/// Lends a cached WebP page preview to `sink` like [`macrodoc_vault_read_pdf_bytes`] (`-3` if
/// uncached).
///
/// # Safety
/// The contract of [`macrodoc_vault_read_pdf_bytes`] applies.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_i32 panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_vault_read_page_preview_webp(
    vault_root_cstr: *const c_char,
    doc_id_cstr: *const c_char,
    page_num: u32,
    context: *mut c_void,
    sink: Option<MacrodocBytesSink>,
) -> i32 {
    catch_ffi_i32(|| {
        let Some(sink) = sink else {
            return ERR_INVALID_ARG;
        };
        // SAFETY: Caller passes valid NUL-terminated UTF-8 C strings when non-null.
        let Ok(vault_root) = (unsafe { parse_cstr_nonempty(vault_root_cstr) }) else {
            return ERR_INVALID_ARG;
        };
        // SAFETY: Caller passes valid NUL-terminated UTF-8 C strings when non-null.
        let Ok(doc_id) = (unsafe { parse_cstr_nonempty(doc_id_cstr) }) else {
            return ERR_INVALID_ARG;
        };
        let bytes = match read_unlocked_vault_preview_webp(&vault_root, &doc_id, page_num) {
            Ok(bytes) => bytes,
            Err(code) => return code,
        };
        // SAFETY: `bytes` outlives the call, and the caller contracts `sink` accepts `context`.
        unsafe { sink(context, bytes.as_ptr(), bytes.len()) };
        0
    })
}

/// Encodes an OS-rendered `RGBA8` thumbnail into lossless WebP and commits it to encrypted CAS
/// for `doc_id` page `page_num` (lazy thumbnail caching for imported PDFs).
///
/// # Safety
/// `vault_root_cstr` and `doc_id_cstr` must be valid NUL-terminated UTF-8 strings; `rgba8_ptr`
/// must point to `width * height * 4` readable bytes.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_i32 panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_vault_store_page_preview_rgba8(
    vault_root_cstr: *const c_char,
    doc_id_cstr: *const c_char,
    page_num: u32,
    rgba8_ptr: *const u8,
    width: u32,
    height: u32,
) -> i32 {
    catch_ffi_i32(|| {
        if rgba8_ptr.is_null() {
            return ERR_INVALID_ARG;
        }
        // SAFETY: Caller passes valid NUL-terminated UTF-8 C strings when non-null.
        let Ok(vault_root) = (unsafe { parse_cstr_nonempty(vault_root_cstr) }) else {
            return ERR_INVALID_ARG;
        };
        // SAFETY: Caller passes valid NUL-terminated UTF-8 C strings when non-null.
        let Ok(doc_id) = (unsafe { parse_cstr_nonempty(doc_id_cstr) }) else {
            return ERR_INVALID_ARG;
        };
        let Some(byte_len) = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
        else {
            return ERR_INVALID_ARG;
        };
        // SAFETY: Header contracts `rgba8_ptr` points to `width * height * 4` readable bytes.
        let rgba8 = unsafe { std::slice::from_raw_parts(rgba8_ptr, byte_len) };
        match store_unlocked_vault_preview_rgba8(
            &vault_root,
            &doc_id,
            page_num,
            rgba8,
            width,
            height,
        ) {
            Ok(()) => 0,
            Err(code) => code,
        }
    })
}
