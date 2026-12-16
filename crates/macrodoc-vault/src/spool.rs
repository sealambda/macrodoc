// SPDX-License-Identifier: MPL-2.0

//! Encrypted `K_spool` POSIX `fd` `pwrite()`/`pread()` scratch spooler and transient
//! anonymous RAM slab allocator (`16 KiB` page-aligned, zero decrypted file-backed `mmap`).
//!
//! Safety & VM invariants:
//! - Zero decrypted file-backed `mmap` (`MAP_SHARED`).
//! - Zero `posix_madvise` or `POSIX_MADV_DONTNEED`.
//! - Anonymous RAM slabs align sizes to `16,384` bytes (`0x4000`) per Android 17 NDK page rules,
//!   zero memory before releasing, and use `MADV_FREE_REUSABLE`/`munmap()` (Darwin) or
//!   `MADV_DONTNEED`/`munmap()` (Linux/Android).

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::ptr::{NonNull, null_mut};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rand::TryRng;
use rand::rngs::SysRng;
use sha2::{Digest, Sha256};
use thiserror::Error;
use zeroize::{Zeroize, Zeroizing};

use crate::mdocstr2::{
    MDOCSTR2_CHUNK_PLAIN_LEN, MDOCSTR2_HEADER_LEN, MDOCSTR2_TAG_LEN, MdocStreamHeader,
};
use crate::{MdocStreamCipher, StreamAlgorithm, StreamError};
use macrodoc_imaging::Sha256Digest;

/// Android 17 (API 37) and Apple Silicon 16 KB (`0x4000`) VM page alignment.
pub const ANON_PAGE_ALIGN: usize = 16_384;

/// Hard NV12/strip capture spool disk quota (`512 MiB`).
pub const DEFAULT_MAX_SPOOL_DISK_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum SpoolError {
    #[error("I/O failure on encrypted spool: {0}")]
    Io(#[from] std::io::Error),
    #[error("MDOCSTR2 cipher failure: {0}")]
    Cipher(#[from] StreamError),
    #[error("CSPRNG failure")]
    RngFailed,
    #[error("spool entry {0} not found")]
    NotFound(u64),
    #[error("anonymous slab allocation failed ({0} bytes)")]
    SlabAllocFailed(usize),
    #[error("slab capacity limit exceeded: requested {requested} B, max {limit} B")]
    SlabBudgetExceeded { requested: usize, limit: usize },
    #[error("spool disk quota exceeded: used {used} + requested {requested} > max {limit} B")]
    DiskQuotaExceeded {
        used: u64,
        requested: u64,
        limit: u64,
    },
    #[error("duplicate write to spool chunk index {0}")]
    DuplicateChunkWrite(u32),
}

/// Global/shared byte tracker for transient anonymous RAM slabs.
#[derive(Debug, Default)]
pub struct SlabAccounting {
    active_bytes: AtomicUsize,
    peak_bytes: AtomicUsize,
}

impl SlabAccounting {
    pub fn active_bytes(&self) -> usize {
        self.active_bytes.load(Ordering::Relaxed)
    }

    pub fn peak_bytes(&self) -> usize {
        self.peak_bytes.load(Ordering::Relaxed)
    }

    fn record_alloc(&self, bytes: usize) {
        let now = self.active_bytes.fetch_add(bytes, Ordering::AcqRel) + bytes;
        self.peak_bytes.fetch_max(now, Ordering::AcqRel);
    }

    fn try_reserve(&self, bytes: usize, limit: usize) -> Result<(), SpoolError> {
        let mut cur = self.active_bytes.load(Ordering::Acquire);
        loop {
            let next = cur
                .checked_add(bytes)
                .ok_or(SpoolError::SlabBudgetExceeded {
                    requested: usize::MAX,
                    limit,
                })?;
            if next > limit {
                return Err(SpoolError::SlabBudgetExceeded {
                    requested: next,
                    limit,
                });
            }
            match self.active_bytes.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.peak_bytes.fetch_max(next, Ordering::AcqRel);
                    return Ok(());
                }
                Err(observed) => cur = observed,
            }
        }
    }

    fn record_free(&self, bytes: usize) {
        self.active_bytes.fetch_sub(bytes, Ordering::AcqRel);
    }
}

/// Transient anonymous RAM slab (`MAP_ANON | MAP_PRIVATE`), 16 KB page-aligned,
/// zeroed and discarded via OS-specific `madvise` before `munmap()` on drop.
pub struct AnonRamSlab {
    ptr: NonNull<u8>,
    len: usize,
    aligned_len: usize,
    accounting: Option<Arc<SlabAccounting>>,
}

#[expect(
    unsafe_code,
    reason = "NonNull pointer inside owned AnonRamSlab requires Send/Sync"
)]
// SAFETY: Ownership of the private anonymous mapping is exclusive to `AnonRamSlab`.
unsafe impl Send for AnonRamSlab {}
#[expect(
    unsafe_code,
    reason = "NonNull pointer inside owned AnonRamSlab requires Send/Sync"
)]
// SAFETY: Shared references to `AnonRamSlab` only expose immutable `&[u8]` slices.
unsafe impl Sync for AnonRamSlab {}

impl AnonRamSlab {
    /// Allocates a private anonymous RAM slab rounded up to `16,384`-byte page alignment.
    #[expect(
        unsafe_code,
        reason = "POSIX anonymous mmap allocation for page-aligned RAM slab"
    )]
    pub fn allocate(
        len: usize,
        accounting: Option<Arc<SlabAccounting>>,
    ) -> Result<Self, SpoolError> {
        let len_nonzero = len.max(1);
        let aligned_len = len_nonzero
            .checked_next_multiple_of(ANON_PAGE_ALIGN)
            .ok_or(SpoolError::SlabAllocFailed(len))?;

        // SAFETY: `MAP_ANON | MAP_PRIVATE` with fd -1 allocates zero-initialized anonymous RAM.
        let raw = unsafe {
            libc::mmap(
                null_mut(),
                aligned_len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_ANON | libc::MAP_PRIVATE,
                -1,
                0,
            )
        };
        if raw == libc::MAP_FAILED || raw.is_null() {
            return Err(SpoolError::SlabAllocFailed(aligned_len));
        }
        let ptr = NonNull::new(raw.cast::<u8>()).ok_or(SpoolError::SlabAllocFailed(aligned_len))?;
        if let Some(acc) = &accounting {
            acc.record_alloc(aligned_len);
        }
        Ok(Self {
            ptr,
            len,
            aligned_len,
            accounting,
        })
    }

    /// Atomically reserves slab budget via CAS before `mmap`ping so concurrent callers cannot exceed `limit`.
    #[expect(
        unsafe_code,
        reason = "POSIX anonymous mmap allocation for budgeted RAM slab"
    )]
    fn allocate_within_budget(
        len: usize,
        accounting: Arc<SlabAccounting>,
        limit: usize,
    ) -> Result<Self, SpoolError> {
        let len_nonzero = len.max(1);
        let aligned_len = len_nonzero
            .checked_next_multiple_of(ANON_PAGE_ALIGN)
            .ok_or(SpoolError::SlabAllocFailed(len))?;
        accounting.try_reserve(aligned_len, limit)?;
        // SAFETY: `MAP_ANON | MAP_PRIVATE` with fd -1 allocates zero-initialized anonymous RAM.
        let raw = unsafe {
            libc::mmap(
                null_mut(),
                aligned_len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_ANON | libc::MAP_PRIVATE,
                -1,
                0,
            )
        };
        if raw == libc::MAP_FAILED || raw.is_null() {
            accounting.record_free(aligned_len);
            return Err(SpoolError::SlabAllocFailed(aligned_len));
        }
        let Some(ptr) = NonNull::new(raw.cast::<u8>()) else {
            accounting.record_free(aligned_len);
            return Err(SpoolError::SlabAllocFailed(aligned_len));
        };
        Ok(Self {
            ptr,
            len,
            aligned_len,
            accounting: Some(accounting),
        })
    }

    /// Reads the usable slice of the slab.
    #[expect(unsafe_code, reason = "slice view over owned anonymous mmap slab")]
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: `ptr` is valid for `aligned_len >= len` bytes and uniquely borrowed.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    /// Mutable view of the usable slice of the slab.
    #[expect(
        unsafe_code,
        reason = "exclusive mutable slice view over owned anonymous mmap slab"
    )]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: `ptr` is valid for `aligned_len >= len` bytes and exclusively borrowed.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }

    pub fn aligned_len(&self) -> usize {
        self.aligned_len
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl Drop for AnonRamSlab {
    #[expect(
        unsafe_code,
        reason = "zeroize, madvise, and munmap owned anonymous mmap slab"
    )]
    fn drop(&mut self) {
        // SAFETY: `ptr` is exclusively owned for `aligned_len` writable bytes until `munmap`.
        let slice = unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.aligned_len) };
        slice.zeroize();

        #[cfg(any(target_os = "macos", target_os = "ios"))]
        // SAFETY: `ptr` and `aligned_len` form a live page-aligned anonymous mapping.
        let _ = unsafe {
            libc::madvise(
                self.ptr.as_ptr().cast(),
                self.aligned_len,
                libc::MADV_FREE_REUSABLE,
            )
        };

        #[cfg(any(target_os = "linux", target_os = "android"))]
        // SAFETY: `ptr` and `aligned_len` form a live page-aligned anonymous mapping.
        let _ = unsafe {
            libc::madvise(
                self.ptr.as_ptr().cast(),
                self.aligned_len,
                libc::MADV_DONTNEED,
            )
        };

        // SAFETY: `ptr` and `aligned_len` came directly from `libc::mmap` in `Self::allocate*`.
        let _ = unsafe { libc::munmap(self.ptr.as_ptr().cast(), self.aligned_len) };
        if let Some(acc) = &self.accounting {
            acc.record_free(self.aligned_len);
        }
    }
}

fn lock_unpoisoned<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Metadata recorded strictly in RAM for each encrypted entry in `VolatileSpool`.
#[derive(Debug, Clone)]
pub struct SpoolEntryMeta {
    pub handle: u64,
    pub rel_path: PathBuf,
    pub plaintext_len: usize,
    pub disk_bytes: u64,
    pub plaintext_sha256: Sha256Digest,
    pub header: MdocStreamHeader,
}

/// Ephemeral `K_spool` POSIX `fd` `pwrite()`/`pread()` scratch spooler.
///
/// The 256-bit key `k_spool` exists solely inside `Zeroizing<[u8; 32]>` RAM and is
/// never written to NVMe; files become cryptographically erased on process exit or drop.
pub struct VolatileSpool {
    root_dir: PathBuf,
    k_spool: Zeroizing<[u8; 32]>,
    slab_budget_bytes: usize,
    max_disk_bytes: u64,
    disk_bytes_used: AtomicU64,
    slab_accounting: Arc<SlabAccounting>,
    next_handle: Mutex<u64>,
    entries: Mutex<HashMap<u64, SpoolEntryMeta>>,
}

impl VolatileSpool {
    /// Creates a volatile spool in `root_dir` with a fresh 256-bit `K_spool` key,
    /// sweeping any stale `spool_*.mdocstr2` / `.mdocstr1` files left behind by a crashed process.
    pub fn new(root_dir: impl AsRef<Path>, slab_budget_bytes: usize) -> Result<Self, SpoolError> {
        Self::with_disk_quota(root_dir, slab_budget_bytes, DEFAULT_MAX_SPOOL_DISK_BYTES)
    }

    pub fn with_disk_quota(
        root_dir: impl AsRef<Path>,
        slab_budget_bytes: usize,
        max_disk_bytes: u64,
    ) -> Result<Self, SpoolError> {
        let root_dir = root_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&root_dir)?;
        if let Ok(rd) = std::fs::read_dir(&root_dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if let Some(name) = p.file_name().and_then(|s| s.to_str())
                    && name.starts_with("spool_")
                    && (name.ends_with(".mdocstr2") || name.ends_with(".mdocstr1"))
                {
                    std::fs::remove_file(&p).ok();
                }
            }
        }
        let mut key = Zeroizing::new([0u8; 32]);
        SysRng
            .try_fill_bytes(key.as_mut())
            .map_err(|_| SpoolError::RngFailed)?;
        Ok(Self {
            root_dir,
            k_spool: key,
            slab_budget_bytes,
            max_disk_bytes,
            disk_bytes_used: AtomicU64::new(0),
            slab_accounting: Arc::new(SlabAccounting::default()),
            next_handle: Mutex::new(1),
            entries: Mutex::new(HashMap::new()),
        })
    }

    pub fn disk_bytes_used(&self) -> u64 {
        self.disk_bytes_used.load(Ordering::Acquire)
    }

    fn reserve_disk_bytes(&self, bytes: u64) -> Result<(), SpoolError> {
        let mut cur = self.disk_bytes_used.load(Ordering::Acquire);
        loop {
            let next = cur
                .checked_add(bytes)
                .ok_or(SpoolError::DiskQuotaExceeded {
                    used: cur,
                    requested: bytes,
                    limit: self.max_disk_bytes,
                })?;
            if next > self.max_disk_bytes {
                return Err(SpoolError::DiskQuotaExceeded {
                    used: cur,
                    requested: bytes,
                    limit: self.max_disk_bytes,
                });
            }
            match self.disk_bytes_used.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Ok(()),
                Err(obs) => cur = obs,
            }
        }
    }

    pub fn slab_accounting(&self) -> Arc<SlabAccounting> {
        Arc::clone(&self.slab_accounting)
    }

    /// Streams `plaintext` in write-once 64 KiB `MDOCSTR2` chunks via POSIX `pwrite()` (`FileExt::write_all_at`)
    /// using at most one 64 KiB staging slab buffer and enforcing the `512 MiB` disk quota.
    pub fn write_encrypted(&self, tag: &str, plaintext: &[u8]) -> Result<u64, SpoolError> {
        let header = MdocStreamHeader::generate(StreamAlgorithm::Aes256Gcm)?;
        let digest = Sha256Digest(Sha256::digest(plaintext).into());
        let cipher = MdocStreamCipher::new(&self.k_spool, header, digest)?;
        let disk_bytes = MdocStreamCipher::expected_cipher_len(plaintext.len());

        // Enforce 512 MiB flash quota + single 16 KB-aligned transient slab BEFORE creating files.
        self.reserve_disk_bytes(disk_bytes)?;
        let chunk_buf_cap = MDOCSTR2_CHUNK_PLAIN_LEN + MDOCSTR2_TAG_LEN;
        let io_slab_res = AnonRamSlab::allocate_within_budget(
            chunk_buf_cap,
            Arc::clone(&self.slab_accounting),
            self.slab_budget_bytes,
        );
        let mut io_slab = match io_slab_res {
            Ok(s) => s,
            Err(e) => {
                self.disk_bytes_used.fetch_sub(disk_bytes, Ordering::AcqRel);
                return Err(e);
            }
        };

        let mut handle_guard = lock_unpoisoned(&self.next_handle);
        let handle = *handle_guard;
        *handle_guard += 1;
        drop(handle_guard);

        let safe_tag: String = tag
            .chars()
            .take(32)
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let safe_tag = if safe_tag.is_empty() {
            "blob".to_owned()
        } else {
            safe_tag
        };

        let rel_path = PathBuf::from(format!("spool_{handle}_{safe_tag}.mdocstr2"));
        let full_path = self.root_dir.join(&rel_path);
        let write_res = write_encrypted_spool_file(&full_path, &cipher, plaintext, &mut io_slab);
        if let Err(err) = write_res {
            std::fs::remove_file(&full_path).ok();
            self.disk_bytes_used.fetch_sub(disk_bytes, Ordering::AcqRel);
            return Err(err);
        }

        lock_unpoisoned(&self.entries).insert(
            handle,
            SpoolEntryMeta {
                handle,
                rel_path,
                plaintext_len: plaintext.len(),
                disk_bytes,
                plaintext_sha256: digest,
                header,
            },
        );
        Ok(handle)
    }

    /// Decrypts a single 64 KiB chunk at `chunk_index` in O(1) via POSIX `pread()` (`read_exact_at`).
    pub fn read_chunk_o1(&self, handle: u64, chunk_index: u32) -> Result<Vec<u8>, SpoolError> {
        let meta = lock_unpoisoned(&self.entries)
            .get(&handle)
            .cloned()
            .ok_or(SpoolError::NotFound(handle))?;

        let (offset, ct_len, is_final) =
            MdocStreamCipher::chunk_byte_range(meta.plaintext_len, chunk_index)?;
        let full_path = self.root_dir.join(&meta.rel_path);
        let file = File::open(full_path)?;
        let mut ct_buf = vec![0u8; ct_len];
        file.read_exact_at(&mut ct_buf, offset)?;

        let cipher = MdocStreamCipher::new(&self.k_spool, meta.header, meta.plaintext_sha256)?;
        Ok(cipher.open_chunk(chunk_index, is_final, &ct_buf)?)
    }

    /// Reads an entire spooled object into a fresh 16 KB-aligned transient `AnonRamSlab`.
    pub fn read_into_anon_slab(&self, handle: u64) -> Result<AnonRamSlab, SpoolError> {
        let meta = lock_unpoisoned(&self.entries)
            .get(&handle)
            .cloned()
            .ok_or(SpoolError::NotFound(handle))?;

        let mut slab = AnonRamSlab::allocate_within_budget(
            meta.plaintext_len,
            Arc::clone(&self.slab_accounting),
            self.slab_budget_bytes,
        )?;

        let full_path = self.root_dir.join(&meta.rel_path);
        let file = File::open(full_path)?;
        let total_chunks = meta.plaintext_len.div_ceil(MDOCSTR2_CHUNK_PLAIN_LEN).max(1);
        let cipher = MdocStreamCipher::new(&self.k_spool, meta.header, meta.plaintext_sha256)?;
        let mut hasher = Sha256::new();
        let mut out_off = 0usize;

        for idx in 0..total_chunks {
            let (offset, ct_len, is_final) =
                MdocStreamCipher::chunk_byte_range(meta.plaintext_len, idx as u32)?;
            let mut ct = vec![0u8; ct_len];
            file.read_exact_at(&mut ct, offset)?;
            let pt = Zeroizing::new(cipher.open_chunk(idx as u32, is_final, &ct)?);
            hasher.update(pt.as_slice());
            if !pt.is_empty() {
                slab.as_mut_slice()[out_off..out_off + pt.len()].copy_from_slice(&pt);
                out_off += pt.len();
            }
        }

        let actual = Sha256Digest(hasher.finalize().into());
        if !actual.ct_eq(&meta.plaintext_sha256) {
            return Err(SpoolError::Cipher(StreamError::PlaintextHashMismatch {
                expected: meta.plaintext_sha256,
                actual,
            }));
        }
        Ok(slab)
    }

    /// Removes and unlinks a single spool entry.
    pub fn remove(&self, handle: u64) -> Result<(), SpoolError> {
        if let Some(meta) = lock_unpoisoned(&self.entries).remove(&handle) {
            self.disk_bytes_used
                .fetch_sub(meta.disk_bytes, Ordering::AcqRel);
            let full_path = self.root_dir.join(&meta.rel_path);
            std::fs::remove_file(full_path).ok();
        }
        Ok(())
    }

    /// Returns the on-disk path of an entry for audit inspection tests.
    pub fn entry_disk_path(&self, handle: u64) -> Option<PathBuf> {
        lock_unpoisoned(&self.entries)
            .get(&handle)
            .map(|m| self.root_dir.join(&m.rel_path))
    }
}

fn write_encrypted_spool_file(
    full_path: &Path,
    cipher: &MdocStreamCipher,
    plaintext: &[u8],
    io_slab: &mut AnonRamSlab,
) -> Result<(), SpoolError> {
    let file = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(full_path)?;
    file.write_all_at(cipher.header_bytes(), 0)?;
    let mut offset = MDOCSTR2_HEADER_LEN as u64;
    let mut written_chunks: HashSet<u32> = HashSet::new();

    if plaintext.is_empty() {
        if !written_chunks.insert(0) {
            return Err(SpoolError::DuplicateChunkWrite(0));
        }
        let ct = cipher.seal_chunk(0, true, &[])?;
        io_slab.as_mut_slice()[..ct.len()].copy_from_slice(&ct);
        file.write_all_at(&io_slab.as_slice()[..ct.len()], offset)?;
        return Ok(());
    }

    let chunks: Vec<&[u8]> = plaintext.chunks(MDOCSTR2_CHUNK_PLAIN_LEN).collect();
    let last_idx = chunks.len() - 1;
    for (idx, chunk) in chunks.into_iter().enumerate() {
        let chunk_idx = idx as u32;
        if !written_chunks.insert(chunk_idx) {
            return Err(SpoolError::DuplicateChunkWrite(chunk_idx));
        }
        let ct = cipher.seal_chunk(chunk_idx, idx == last_idx, chunk)?;
        io_slab.as_mut_slice()[..ct.len()].copy_from_slice(&ct);
        file.write_all_at(&io_slab.as_slice()[..ct.len()], offset)?;
        offset += ct.len() as u64;
    }
    // Volatile spool files are bound to an ephemeral RAM-only K_spool; skip F_FULLFSYNC barrier.
    Ok(())
}

impl Drop for VolatileSpool {
    fn drop(&mut self) {
        let paths: Vec<PathBuf> = {
            let mut guard = lock_unpoisoned(&self.entries);
            guard
                .drain()
                .map(|(_, m)| self.root_dir.join(m.rel_path))
                .collect()
        };
        for p in paths {
            std::fs::remove_file(p).ok();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shannon_entropy_bits_per_byte(bytes: &[u8]) -> f64 {
        let mut counts = [0u64; 256];
        for &b in bytes {
            counts[b as usize] += 1;
        }
        let n = bytes.len() as f64;
        counts
            .iter()
            .filter(|&&c| c > 0)
            .map(|&c| {
                let p = (c as f64) / n;
                -p * p.log2()
            })
            .sum()
    }

    #[test]
    fn spool_50_pages_letter_rgb8_within_128mib_slab_and_high_entropy() {
        let tmp = std::env::temp_dir().join(format!("macrodoc_spool_test_{}", std::process::id()));
        std::fs::remove_dir_all(&tmp).ok();
        // 128 MiB per-slab working budget
        let spool = VolatileSpool::new(&tmp, 128 * 1024 * 1024).unwrap();

        // Stream 50 pages simulating 3400x4400 RGB8 size metadata (~42.80 MiB total capacity checked per-page)
        // Use a 1 MiB slice with repetitive plaintext pixel pattern (would fail if unencrypted) across 50 writes,
        // plus one full 42.80 MiB (`44_880_000 B`) page test proving <= 128 MiB slab ceiling.
        let pattern_block = vec![0xAAu8; 44_880_000]; // 42.80 MiB repeated 0xAA pixels
        let h_big = spool.write_encrypted("big_page", &pattern_block).unwrap();
        let disk_path = spool.entry_disk_path(h_big).unwrap();
        let disk_bytes = std::fs::read(&disk_path).unwrap();
        let entropy = shannon_entropy_bits_per_byte(&disk_bytes[MDOCSTR2_HEADER_LEN..]);
        assert!(
            entropy > 7.98,
            "ciphertext Shannon entropy too low: {entropy}"
        );
        // Assert zero plaintext runs of 16 bytes of 0xAA anywhere on disk
        assert!(
            !disk_bytes.windows(16).any(|w| w == [0xAAu8; 16]),
            "plaintext pixel run leaked to disk"
        );
        {
            let slab = spool.read_into_anon_slab(h_big).unwrap();
            assert_eq!(slab.len(), pattern_block.len());
            assert_eq!(slab.aligned_len() % ANON_PAGE_ALIGN, 0);
            assert_eq!(slab.as_slice()[0], 0xAA);
            assert_eq!(slab.as_slice()[pattern_block.len() - 1], 0xAA);
        }
        spool.remove(h_big).unwrap();

        // Now stream 50 sequential pages checking cumulative peak active slabs stay well <= 128 MiB
        let page_chunk = vec![0x5Cu8; 1024 * 1024];
        for i in 0..50 {
            let h = spool
                .write_encrypted(&format!("p{i}"), &page_chunk)
                .unwrap();
            let c0 = spool.read_chunk_o1(h, 0).unwrap();
            assert_eq!(&c0[..64], &[0x5Cu8; 64]);
            spool.remove(h).unwrap();
        }
        assert!(
            spool.slab_accounting().peak_bytes() <= 128 * 1024 * 1024,
            "peak slab exceeded 128 MiB: {}",
            spool.slab_accounting().peak_bytes()
        );
        assert_eq!(spool.slab_accounting().active_bytes(), 0);

        // Regression test: startup sweeps stale crash-leftover `spool_*.mdocstr*` files,
        // and disk quota enforces the configured byte cap cleanly with reclamation on remove.
        let stale = tmp.join("spool_1_leftover.mdocstr2");
        std::fs::write(&stale, b"undecryptable-previous-run").unwrap();
        let spool2 = VolatileSpool::with_disk_quota(&tmp, 128 * 1024 * 1024, 4096).unwrap();
        assert!(!stale.exists(), "stale spool file must be swept on startup");
        let h_new = spool2.write_encrypted("leftover", &[0x11u8; 512]).unwrap();
        assert!(matches!(
            spool2.write_encrypted("too_big", &[0x22u8; 4096]),
            Err(SpoolError::DiskQuotaExceeded { .. })
        ));
        spool2.remove(h_new).unwrap();
        assert_eq!(spool2.disk_bytes_used(), 0);

        std::fs::remove_dir_all(&tmp).ok();
    }
}
