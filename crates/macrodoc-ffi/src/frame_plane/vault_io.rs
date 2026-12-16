// SPDX-License-Identifier: MPL-2.0

//! Vault data-plane C ABI (`D1` RAM-first viewing, `D2` lossless `3u -> 2u` clean-share FD
//! streaming, and encrypted WebP thumbnail caching) with synchronous zeroization on vault lock.

use std::collections::HashMap;
use std::ffi::{CStr, c_char};
use std::fs::File;
use std::io::Write;
use std::os::fd::FromRawFd;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use macrodoc_engine::pdf_scrub::PdfScrubMode;
use macrodoc_engine::vault_ops::{read_vault_page_preview_webp, read_vault_pdf_bytes};
use macrodoc_vault::curation::store_page_preview_webp;
use macrodoc_vault::{
    CasStore, encode_webp_preview_lossless, open_vault_db, volatile_zeroize_and_verify,
};
use zeroize::Zeroizing;

use crate::control_vault::copy_unlocked_db_cas_keys;
use crate::{lock_unpoisoned, normalize_root_path};

use super::catch_ffi_i32;

const ERR_INVALID_ARG: i32 = -2;
const ERR_NOT_FOUND: i32 = -3;
const ERR_IO_OR_CRYPTO: i32 = -4;
const ERR_VAULT_LOCKED: i32 = -5;

type MappedPdfKey = (PathBuf, String);
type MappedPreviewKey = (PathBuf, String, u32);
type MappedPdfMap = Mutex<HashMap<MappedPdfKey, Zeroizing<Vec<u8>>>>;
type MappedPreviewMap = Mutex<HashMap<MappedPreviewKey, Zeroizing<Vec<u8>>>>;
pub(crate) type UnlockedPreviewBytes = (PathBuf, Option<Zeroizing<Vec<u8>>>);

static MAPPED_VAULT_PDFS: OnceLock<MappedPdfMap> = OnceLock::new();
static MAPPED_VAULT_PREVIEWS: OnceLock<MappedPreviewMap> = OnceLock::new();

fn mapped_pdfs() -> &'static MappedPdfMap {
    MAPPED_VAULT_PDFS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn mapped_previews() -> &'static MappedPreviewMap {
    MAPPED_VAULT_PREVIEWS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Synchronously removes and zeroizes every mapped vault PDF and preview buffer for `vault_root`.
/// Invoked inside `macrodoc_control_lock_vault` on `0s` vault lock.
pub(crate) fn wipe_mapped_vault_buffers(vault_root: &Path) {
    lock_unpoisoned(mapped_pdfs()).retain(|(root, _), _| root != vault_root);
    lock_unpoisoned(mapped_previews()).retain(|(root, _, _), _| root != vault_root);
}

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

pub(crate) fn read_unlocked_vault_pdf_bytes(
    vault_root: &str,
    doc_id: &str,
    scrub_mode: PdfScrubMode,
) -> Result<(PathBuf, Zeroizing<Vec<u8>>), i32> {
    let root = normalize_root_path(vault_root).map_err(|_| ERR_INVALID_ARG)?;
    let (mut k_db, mut k_cas) = copy_unlocked_db_cas_keys(&root).ok_or(ERR_VAULT_LOCKED)?;
    let res = read_vault_pdf_bytes(&root, &k_db, &k_cas, doc_id, scrub_mode);
    let _ = volatile_zeroize_and_verify(&mut k_db);
    let _ = volatile_zeroize_and_verify(&mut k_cas);
    match res {
        Ok((bytes, _origin)) => Ok((root, Zeroizing::new(bytes))),
        Err(macrodoc_engine::VaultOpError::InvalidIdentifier(_)) => Err(ERR_NOT_FOUND),
        Err(macrodoc_engine::VaultOpError::VaultLocked) => Err(ERR_VAULT_LOCKED),
        Err(_) => Err(ERR_IO_OR_CRYPTO),
    }
}

pub(crate) fn read_unlocked_vault_preview_webp(
    vault_root: &str,
    doc_id: &str,
    page_num: u32,
) -> Result<UnlockedPreviewBytes, i32> {
    if page_num == 0 {
        return Err(ERR_INVALID_ARG);
    }
    let root = normalize_root_path(vault_root).map_err(|_| ERR_INVALID_ARG)?;
    let (mut k_db, mut k_cas) = copy_unlocked_db_cas_keys(&root).ok_or(ERR_VAULT_LOCKED)?;
    let res = read_vault_page_preview_webp(&root, &k_db, &k_cas, doc_id, page_num);
    let _ = volatile_zeroize_and_verify(&mut k_db);
    let _ = volatile_zeroize_and_verify(&mut k_cas);
    match res {
        Ok(opt) => Ok((root, opt.map(Zeroizing::new))),
        Err(macrodoc_engine::VaultOpError::InvalidIdentifier(_)) => Err(ERR_NOT_FOUND),
        Err(macrodoc_engine::VaultOpError::VaultLocked) => Err(ERR_VAULT_LOCKED),
        Err(_) => Err(ERR_IO_OR_CRYPTO),
    }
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

/// Decrypts a vault PDF into a pinned zeroizing RAM buffer for RAM-first viewing (`D1`).
///
/// # Safety
/// `vault_root_cstr` and `doc_id_cstr` must be valid NUL-terminated UTF-8 strings; `out_ptr` and
/// `out_len` must be valid non-null writable pointers.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_i32 panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_vault_map_pdf_bytes(
    vault_root_cstr: *const c_char,
    doc_id_cstr: *const c_char,
    out_ptr: *mut *const u8,
    out_len: *mut usize,
) -> i32 {
    catch_ffi_i32(|| {
        // SAFETY: Caller passes valid writable output pointers or null.
        let Some(ptr_slot) = (unsafe { out_ptr.as_mut() }) else {
            return -1;
        };
        // SAFETY: Caller passes valid writable output pointers or null.
        let Some(len_slot) = (unsafe { out_len.as_mut() }) else {
            return -1;
        };
        // SAFETY: Caller passes valid NUL-terminated UTF-8 C strings when non-null.
        let Ok(vault_root) = (unsafe { parse_cstr_nonempty(vault_root_cstr) }) else {
            return ERR_INVALID_ARG;
        };
        // SAFETY: Caller passes valid NUL-terminated UTF-8 C strings when non-null.
        let Ok(doc_id) = (unsafe { parse_cstr_nonempty(doc_id_cstr) }) else {
            return ERR_INVALID_ARG;
        };
        let (root, bytes) = match read_unlocked_vault_pdf_bytes(
            &vault_root,
            &doc_id,
            PdfScrubMode::OriginalVerbatim,
        ) {
            Ok(v) => v,
            Err(code) => return code,
        };
        let raw_ptr = bytes.as_ptr();
        let len = bytes.len();
        lock_unpoisoned(mapped_pdfs()).insert((root, doc_id), bytes);
        *ptr_slot = raw_ptr;
        *len_slot = len;
        0
    })
}

/// Releases and zeroizes a pinned vault PDF buffer.
///
/// # Safety
/// `vault_root_cstr` and `doc_id_cstr` must be valid NUL-terminated UTF-8 strings.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_i32 panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_vault_release_pdf_bytes(
    vault_root_cstr: *const c_char,
    doc_id_cstr: *const c_char,
) -> i32 {
    catch_ffi_i32(|| {
        // SAFETY: Caller passes valid NUL-terminated UTF-8 C strings when non-null.
        let Ok(vault_root) = (unsafe { parse_cstr_nonempty(vault_root_cstr) }) else {
            return ERR_INVALID_ARG;
        };
        // SAFETY: Caller passes valid NUL-terminated UTF-8 C strings when non-null.
        let Ok(doc_id) = (unsafe { parse_cstr_nonempty(doc_id_cstr) }) else {
            return ERR_INVALID_ARG;
        };
        let Ok(root) = normalize_root_path(&vault_root) else {
            return ERR_INVALID_ARG;
        };
        if lock_unpoisoned(mapped_pdfs())
            .remove(&(root, doc_id))
            .is_some()
        {
            0
        } else {
            ERR_NOT_FOUND
        }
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
        let (_root, bytes) = match read_unlocked_vault_pdf_bytes(&vault_root, &doc_id, mode) {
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

/// Maps a cached encrypted WebP page preview into a pinned zeroizing buffer (`-3` if uncached).
///
/// # Safety
/// `vault_root_cstr` and `doc_id_cstr` must be valid NUL-terminated UTF-8 strings; `out_ptr` and
/// `out_len` must be valid non-null writable pointers.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_i32 panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_vault_map_page_preview_webp(
    vault_root_cstr: *const c_char,
    doc_id_cstr: *const c_char,
    page_num: u32,
    out_ptr: *mut *const u8,
    out_len: *mut usize,
) -> i32 {
    catch_ffi_i32(|| {
        // SAFETY: Caller passes valid writable output pointers or null.
        let Some(ptr_slot) = (unsafe { out_ptr.as_mut() }) else {
            return -1;
        };
        // SAFETY: Caller passes valid writable output pointers or null.
        let Some(len_slot) = (unsafe { out_len.as_mut() }) else {
            return -1;
        };
        // SAFETY: Caller passes valid NUL-terminated UTF-8 C strings when non-null.
        let Ok(vault_root) = (unsafe { parse_cstr_nonempty(vault_root_cstr) }) else {
            return ERR_INVALID_ARG;
        };
        // SAFETY: Caller passes valid NUL-terminated UTF-8 C strings when non-null.
        let Ok(doc_id) = (unsafe { parse_cstr_nonempty(doc_id_cstr) }) else {
            return ERR_INVALID_ARG;
        };
        let (root, opt_bytes) =
            match read_unlocked_vault_preview_webp(&vault_root, &doc_id, page_num) {
                Ok(v) => v,
                Err(code) => return code,
            };
        let Some(bytes) = opt_bytes else {
            return ERR_NOT_FOUND;
        };
        let raw_ptr = bytes.as_ptr();
        let len = bytes.len();
        lock_unpoisoned(mapped_previews()).insert((root, doc_id, page_num), bytes);
        *ptr_slot = raw_ptr;
        *len_slot = len;
        0
    })
}

/// Releases and zeroizes a pinned page preview WebP buffer.
///
/// # Safety
/// `vault_root_cstr` and `doc_id_cstr` must be valid NUL-terminated UTF-8 strings.
#[expect(
    unsafe_code,
    reason = "Exported C ABI entry point with catch_ffi_i32 panic barrier"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_vault_release_page_preview(
    vault_root_cstr: *const c_char,
    doc_id_cstr: *const c_char,
    page_num: u32,
) -> i32 {
    catch_ffi_i32(|| {
        // SAFETY: Caller passes valid NUL-terminated UTF-8 C strings when non-null.
        let Ok(vault_root) = (unsafe { parse_cstr_nonempty(vault_root_cstr) }) else {
            return ERR_INVALID_ARG;
        };
        // SAFETY: Caller passes valid NUL-terminated UTF-8 C strings when non-null.
        let Ok(doc_id) = (unsafe { parse_cstr_nonempty(doc_id_cstr) }) else {
            return ERR_INVALID_ARG;
        };
        let Ok(root) = normalize_root_path(&vault_root) else {
            return ERR_INVALID_ARG;
        };
        if lock_unpoisoned(mapped_previews())
            .remove(&(root, doc_id, page_num))
            .is_some()
        {
            0
        } else {
            ERR_NOT_FOUND
        }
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
