// SPDX-License-Identifier: MPL-2.0

//! `mlock`-pinned `VaultSessionKeyring` (`K_vault`, `K_db`, `K_cas`, `SK_ingress`),
//! AFU `KEK_outbox` job-key wrapping, and `0 s` / `15 s` lock lifecycle.

use std::ptr::NonNull;
use std::time::{Duration, Instant};

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce as AwsNonce, UnboundKey};
use aws_lc_rs::hmac;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hkdf::Hkdf;
use rand::TryRng;
use rand::rngs::SysRng;
use sha2::Sha256;
use thiserror::Error;
use zeroize::{Zeroize, Zeroizing};

use crate::hpke_ingress::HpkeKeypair;

/// Default unlocked app-switch grace period before automatic `K_vault` zero-wipe.
pub const UNLOCKED_APP_SWITCH_GRACE: Duration = Duration::from_secs(15);

const OUTBOX_JOB_WRAP_INFO: &[u8] = b"macrodoc.v2.outbox.job_wrap";
const OUTBOX_META_SEAL_INFO: &[u8] = b"macrodoc.v1.outbox.meta.seal";

/// Keychain hardware protection tier (`WhenUnlocked` vs. `AfterFirstUnlock`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardwareKeyProtectionTier {
    /// `WhenUnlockedThisDeviceOnly` / StrongBox user-auth-gated (`KEK_vault`, zeroed on lock).
    WhenUnlocked,
    /// `AfterFirstUnlockThisDeviceOnly` (`KEK_outbox`, survives screen lock until BFU reboot).
    AfterFirstUnlock,
}

/// Canonical iOS 27 Keychain item descriptor (`kSecAttrService` namespaced per vault).
///
/// Always omits `kSecAttrAccessGroup` (`access_group = None`) so `Macrodoc-Sideload.ipa`
/// remains strictly 1-App-ID without App-Group entitlements, and namespaces
/// `kSecAttrService = "com.sealambda.macrodoc.v1.<vault_uuid>"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IosKeychainDescriptor {
    pub service: String,
    pub account: String,
    pub access_group: Option<String>,
    pub protection_class: &'static str,
}

impl IosKeychainDescriptor {
    pub fn for_vault(vault_uuid: &str, account: &str, tier: HardwareKeyProtectionTier) -> Self {
        let protection_class = match tier {
            HardwareKeyProtectionTier::WhenUnlocked => {
                "kSecAttrAccessibleWhenUnlockedThisDeviceOnly"
            }
            HardwareKeyProtectionTier::AfterFirstUnlock => {
                "kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly"
            }
        };
        Self {
            service: format!("com.sealambda.macrodoc.v1.{vault_uuid}"),
            account: account.to_owned(),
            access_group: None,
            protection_class,
        }
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum KeystoreError {
    #[error("keystore item not found (OSStatus {os_status})")]
    ItemNotFound { os_status: i32 },
    #[error("keystore interaction not allowed while device screen is locked")]
    InteractionNotAllowed,
    #[error("key unwrap or AEAD authentication failed")]
    UnwrapFailed,
    #[error("hardware key wrap or signing failed: {0}")]
    CryptoFailed(String),
    #[error("vault keyring is locked and zeroized")]
    VaultLocked,
    #[error("CSPRNG failure")]
    RngFailed,
}

/// Wraps a per-job 256-bit `K_job` with a key derived from `KEK_outbox` (`AFU`).
pub fn wrap_outbox_job_key(
    kek_outbox: &[u8; 32],
    job_id: &str,
    k_job: &[u8; 32],
) -> Result<Vec<u8>, KeystoreError> {
    let hk = Hkdf::<Sha256>::new(None, kek_outbox);
    let mut wrap_key = Zeroizing::new([0u8; 32]);
    hk.expand(OUTBOX_JOB_WRAP_INFO, wrap_key.as_mut())
        .map_err(|_| KeystoreError::CryptoFailed("outbox HKDF expand failed".into()))?;

    let mut iv = [0u8; 12];
    SysRng
        .try_fill_bytes(&mut iv)
        .map_err(|_| KeystoreError::RngFailed)?;
    let unbound = UnboundKey::new(&AES_256_GCM, wrap_key.as_ref())
        .map_err(|_| KeystoreError::CryptoFailed("outbox wrap key".into()))?;
    let key = LessSafeKey::new(unbound);
    let mut out = Vec::with_capacity(12 + 32 + 16);
    out.extend_from_slice(&iv);
    out.extend_from_slice(k_job);
    let tag = key
        .seal_in_place_separate_tag(
            AwsNonce::assume_unique_for_key(iv),
            Aad::from(job_id.as_bytes()),
            &mut out[12..44],
        )
        .map_err(|_| KeystoreError::CryptoFailed("outbox job wrap failed".into()))?;
    out.extend_from_slice(tag.as_ref());
    Ok(out)
}

/// Unwraps a per-job 256-bit `K_job` using `KEK_outbox` while `K_vault` remains zeroed (`AFU`).
pub fn unwrap_outbox_job_key(
    kek_outbox: &[u8; 32],
    job_id: &str,
    wrapped: &[u8],
) -> Result<Zeroizing<[u8; 32]>, KeystoreError> {
    if wrapped.len() != 12 + 32 + 16 {
        return Err(KeystoreError::UnwrapFailed);
    }
    let hk = Hkdf::<Sha256>::new(None, kek_outbox);
    let mut wrap_key = Zeroizing::new([0u8; 32]);
    hk.expand(OUTBOX_JOB_WRAP_INFO, wrap_key.as_mut())
        .map_err(|_| KeystoreError::UnwrapFailed)?;

    let unbound = UnboundKey::new(&AES_256_GCM, wrap_key.as_ref())
        .map_err(|_| KeystoreError::UnwrapFailed)?;
    let key = LessSafeKey::new(unbound);
    let mut iv = [0u8; 12];
    iv.copy_from_slice(&wrapped[..12]);
    let mut buf = Zeroizing::new(wrapped[12..].to_vec());
    let pt = key
        .open_in_place(
            AwsNonce::assume_unique_for_key(iv),
            Aad::from(job_id.as_bytes()),
            &mut buf,
        )
        .map_err(|_| KeystoreError::UnwrapFailed)?;
    if pt.len() != 32 {
        return Err(KeystoreError::UnwrapFailed);
    }
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(pt);
    Ok(out)
}

/// Seals per-job sync metadata under a domain-separated HKDF subkey derived from `k_job`
/// (`OUTBOX_META_SEAL_INFO`, never reusing raw `k_job` across `MDOCSTR2` and AES-256-GCM).
pub fn seal_outbox_job_meta(
    k_job: &[u8; 32],
    job_id: &str,
    plaintext: &[u8],
) -> Result<Vec<u8>, KeystoreError> {
    let hk = Hkdf::<Sha256>::new(None, k_job);
    let mut meta_key = Zeroizing::new([0u8; 32]);
    hk.expand(OUTBOX_META_SEAL_INFO, meta_key.as_mut())
        .map_err(|_| KeystoreError::CryptoFailed("outbox meta HKDF expand failed".into()))?;

    let mut iv = [0u8; 12];
    SysRng
        .try_fill_bytes(&mut iv)
        .map_err(|_| KeystoreError::RngFailed)?;
    let unbound = UnboundKey::new(&AES_256_GCM, meta_key.as_ref())
        .map_err(|_| KeystoreError::CryptoFailed("outbox meta seal key".into()))?;
    let key = LessSafeKey::new(unbound);
    let mut out = Vec::with_capacity(12 + plaintext.len() + 16);
    out.extend_from_slice(&iv);
    out.extend_from_slice(plaintext);
    let tag = key
        .seal_in_place_separate_tag(
            AwsNonce::assume_unique_for_key(iv),
            Aad::from(job_id.as_bytes()),
            &mut out[12..],
        )
        .map_err(|_| KeystoreError::CryptoFailed("outbox meta seal failed".into()))?;
    out.extend_from_slice(tag.as_ref());
    Ok(out)
}

/// Unseals per-job sync metadata previously sealed with [`seal_outbox_job_meta`].
pub fn open_outbox_job_meta(
    k_job: &[u8; 32],
    job_id: &str,
    sealed: &[u8],
) -> Result<Vec<u8>, KeystoreError> {
    if sealed.len() < 12 + 16 {
        return Err(KeystoreError::UnwrapFailed);
    }
    let hk = Hkdf::<Sha256>::new(None, k_job);
    let mut meta_key = Zeroizing::new([0u8; 32]);
    hk.expand(OUTBOX_META_SEAL_INFO, meta_key.as_mut())
        .map_err(|_| KeystoreError::UnwrapFailed)?;

    let unbound = UnboundKey::new(&AES_256_GCM, meta_key.as_ref())
        .map_err(|_| KeystoreError::UnwrapFailed)?;
    let key = LessSafeKey::new(unbound);
    let mut iv = [0u8; 12];
    iv.copy_from_slice(&sealed[..12]);
    let mut buf = Zeroizing::new(sealed[12..].to_vec());
    let pt = key
        .open_in_place(
            AwsNonce::assume_unique_for_key(iv),
            Aad::from(job_id.as_bytes()),
            &mut buf,
        )
        .map_err(|_| KeystoreError::UnwrapFailed)?;
    Ok(pt.to_vec())
}

/// Encodes a public key or token as unpadded URL-safe Base64.
pub fn encode_base64_url(data: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(data)
}

pub fn random_bytes_32() -> Result<Zeroizing<[u8; 32]>, KeystoreError> {
    random_32()
}

pub fn random_u64() -> Result<u64, KeystoreError> {
    let mut b = [0u8; 8];
    SysRng
        .try_fill_bytes(&mut b)
        .map_err(|_| KeystoreError::RngFailed)?;
    Ok(u64::from_le_bytes(b))
}

fn random_32() -> Result<Zeroizing<[u8; 32]>, KeystoreError> {
    let mut buf = Zeroizing::new([0u8; 32]);
    SysRng
        .try_fill_bytes(buf.as_mut())
        .map_err(|_| KeystoreError::RngFailed)?;
    Ok(buf)
}

/// Returns current process physical memory footprint (`phys_footprint` via Mach `TASK_VM_INFO`
/// on Apple targets, `VmRSS` via `/proc/self/status` on Linux/Android).
pub fn current_process_footprint_bytes() -> Option<usize> {
    #[cfg(target_vendor = "apple")]
    {
        const TASK_VM_INFO: u32 = 22;
        #[repr(C)]
        #[derive(Default)]
        struct TaskVmInfoRev1 {
            virtual_size: u64,
            region_count: i32,
            page_size: i32,
            resident_size: u64,
            resident_size_peak: u64,
            device: u64,
            device_peak: u64,
            internal: u64,
            internal_peak: u64,
            external: u64,
            external_peak: u64,
            reusable: u64,
            reusable_peak: u64,
            purgeable_volatile_pmap: u64,
            purgeable_volatile_resident: u64,
            purgeable_volatile_virtual: u64,
            compressed: u64,
            compressed_peak: u64,
            compressed_lifetime: u64,
            phys_footprint: u64,
        }

        let mut info = TaskVmInfoRev1::default();
        #[expect(
            unsafe_code,
            reason = "Queries Mach TASK_VM_INFO phys_footprint via libc::task_info"
        )]
        let kr = {
            unsafe extern "C" {
                static mach_task_self_: libc::mach_port_t;
            }
            let mut count =
                (size_of::<TaskVmInfoRev1>() / size_of::<u32>()) as libc::mach_msg_type_number_t;
            // SAFETY: `mach_task_self_` is a read-only process-wide Mach port initialized by dyld.
            let task = unsafe { mach_task_self_ };
            // SAFETY: `info` matches `<mach/task_info.h>` `struct task_vm_info` through rev1 (`TASK_VM_INFO_REV1_COUNT == 38`).
            unsafe {
                libc::task_info(
                    task,
                    TASK_VM_INFO,
                    (&raw mut info).cast::<libc::integer_t>(),
                    &raw mut count,
                )
            }
        };
        if kr == libc::KERN_SUCCESS {
            let bytes = if info.phys_footprint > 0 {
                info.phys_footprint
            } else {
                info.resident_size
            };
            return (bytes > 0).then(|| usize::try_from(bytes).ok()).flatten();
        }
        None
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                let kb: usize = rest.split_whitespace().next()?.parse().ok()?;
                return kb.checked_mul(1024);
            }
        }
        None
    }
    #[cfg(not(any(target_vendor = "apple", target_os = "linux", target_os = "android")))]
    {
        None
    }
}

/// Dedicated 16 KB (`0x4000`, `AGENTS.md §9`) anonymous page backing `MlockedKey32` so
/// `mlock`/`munlock` and Linux/Android `madvise(MADV_DONTDUMP)` operate on an exclusive
/// page-aligned region without ever unlocking sibling heap keys.
const MLOCK_PAGE_BYTES: usize = 16_384;

/// Locks `ptr..ptr+len` in RAM (`mlock` + Linux/Android `MADV_DONTDUMP`), returning whether `mlock` succeeded.
#[expect(
    unsafe_code,
    reason = "Locks exclusive page-aligned key mapping in RAM via POSIX mlock/madvise"
)]
fn mlock_pinned(ptr: *const u8, len: usize) -> bool {
    // SAFETY: `ptr` points to a live page-aligned anonymous mapping of `len` bytes.
    let locked = unsafe { libc::mlock(ptr.cast(), len) } == 0;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    // SAFETY: `ptr..ptr+len` is the same live exclusive anonymous mapping.
    unsafe {
        let _ = libc::madvise(ptr.cast_mut().cast(), len, libc::MADV_DONTDUMP);
    }
    locked
}

#[expect(
    unsafe_code,
    reason = "Unlocks exclusive page-aligned key mapping prior to munmap"
)]
fn munlock_pinned(ptr: *const u8, len: usize) {
    // SAFETY: `ptr` points to the same live exclusive allocation passed to `mlock_pinned`.
    unsafe {
        let _ = libc::munlock(ptr.cast(), len);
    }
}

/// Zeroizes `buf` and performs volatile reads across every byte to verify `0x00` residency.
#[expect(
    unsafe_code,
    reason = "Reads bytes via read_volatile to verify dead-store elimination did not drop zeroization"
)]
pub fn volatile_zeroize_and_verify(buf: &mut [u8]) -> bool {
    buf.zeroize();
    let mut all_zero = true;
    for byte in buf.iter() {
        // SAFETY: `byte` is a valid reference to an initialized byte inside `buf`.
        if unsafe { std::ptr::read_volatile(byte) } != 0 {
            all_zero = false;
        }
    }
    all_zero
}

enum MlockedBacking {
    Mmap {
        ptr: NonNull<u8>,
        len: usize,
        is_mlocked: bool,
    },
    HeapFallback(Box<[u8; 32]>),
}

/// Dedicated 16 KB page-aligned, `mlock`-protected 32-byte key slot that wipes with volatile verification.
pub struct MlockedKey32 {
    backing: MlockedBacking,
}

#[expect(
    unsafe_code,
    reason = "MlockedKey32 uniquely owns its anonymous mapping and has no shared mutable aliasing"
)]
// SAFETY: `MlockedKey32` uniquely owns its anonymous mapping / heap box and does not share mutable aliasing.
unsafe impl Send for MlockedKey32 {}

#[expect(
    unsafe_code,
    reason = "MlockedKey32 exposes only immutable reads via &self without interior mutability"
)]
// SAFETY: `&MlockedKey32` only permits shared immutable reads of the owned key buffer.
unsafe impl Sync for MlockedKey32 {}

impl MlockedKey32 {
    #[expect(
        unsafe_code,
        reason = "Allocates exclusive page-aligned anonymous mapping via POSIX mmap for mlock isolation"
    )]
    pub fn from_bytes(mut bytes: [u8; 32]) -> Self {
        // SAFETY: Anonymous private 16 KB mapping with no file descriptor.
        let raw = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                MLOCK_PAGE_BYTES,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            )
        };
        let backing = if raw != libc::MAP_FAILED
            && let Some(ptr) = NonNull::new(raw.cast::<u8>())
        {
            let is_mlocked = mlock_pinned(ptr.as_ptr(), MLOCK_PAGE_BYTES);
            // SAFETY: Mapping has `MLOCK_PAGE_BYTES >= 32` writable bytes exclusively owned by `Self`.
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.as_ptr(), 32);
            }
            MlockedBacking::Mmap {
                ptr,
                len: MLOCK_PAGE_BYTES,
                is_mlocked,
            }
        } else {
            // Never call mlock/munlock on a shared heap page (unlocking would unpin sibling allocations).
            MlockedBacking::HeapFallback(Box::new(bytes))
        };
        bytes.zeroize();
        Self { backing }
    }

    #[expect(
        unsafe_code,
        reason = "Borrows initialized 32-byte key prefix from exclusive mmap page"
    )]
    pub fn as_bytes(&self) -> &[u8; 32] {
        match &self.backing {
            MlockedBacking::Mmap { ptr, .. } => {
                // SAFETY: First 32 bytes of owned 16 KB mapping are initialized and live for `&self`.
                unsafe { &*ptr.as_ptr().cast::<[u8; 32]>() }
            }
            MlockedBacking::HeapFallback(inner) => inner,
        }
    }

    #[expect(
        unsafe_code,
        reason = "Exclusively borrows initialized 32-byte key prefix from owned mmap page"
    )]
    fn as_bytes_mut(&mut self) -> &mut [u8; 32] {
        match &mut self.backing {
            MlockedBacking::Mmap { ptr, .. } => {
                // SAFETY: First 32 bytes of owned 16 KB mapping are exclusively borrowed by `&mut self`.
                unsafe { &mut *ptr.as_ptr().cast::<[u8; 32]>() }
            }
            MlockedBacking::HeapFallback(inner) => inner,
        }
    }

    pub fn as_ptr(&self) -> *const u8 {
        match &self.backing {
            MlockedBacking::Mmap { ptr, .. } => ptr.as_ptr(),
            MlockedBacking::HeapFallback(inner) => inner.as_ptr(),
        }
    }

    pub fn zero_wipe(&mut self) -> bool {
        volatile_zeroize_and_verify(self.as_bytes_mut())
    }

    /// Reads current memory bytes via `read_volatile` for lock-wipe audit tests.
    #[expect(
        unsafe_code,
        reason = "Reads owned key bytes via read_volatile for lock-wipe audit verification"
    )]
    pub fn read_volatile_snapshot(&self) -> [u8; 32] {
        let mut out = [0u8; 32];
        for (slot, byte) in out.iter_mut().zip(self.as_bytes().iter()) {
            // SAFETY: `byte` is a valid reference inside the owned 32-byte key slot.
            *slot = unsafe { std::ptr::read_volatile(byte) };
        }
        out
    }
}

impl Drop for MlockedKey32 {
    #[expect(
        unsafe_code,
        reason = "Releases exclusive anonymous mmap allocation via POSIX munmap on Drop"
    )]
    fn drop(&mut self) {
        let _ = volatile_zeroize_and_verify(self.as_bytes_mut());
        match &self.backing {
            MlockedBacking::Mmap {
                ptr,
                len,
                is_mlocked,
            } => {
                if *is_mlocked {
                    munlock_pinned(ptr.as_ptr(), *len);
                }
                // SAFETY: `ptr` and `len` came directly from `libc::mmap` above.
                unsafe {
                    let _ = libc::munmap(ptr.as_ptr().cast(), *len);
                }
            }
            MlockedBacking::HeapFallback(_) => {}
        }
    }
}

/// Active Tier-1 archive vault session keys (`K_vault`, `K_db`, `K_cas`, `SK_ingress`) with
/// `0 s` screen-lock zero-wipe and `15 s` unlocked app-switch grace.
pub struct VaultSessionKeyring {
    vault_uuid: [u8; 16],
    k_vault: MlockedKey32,
    k_db: MlockedKey32,
    k_cas: MlockedKey32,
    sk_ingress: MlockedKey32,
    unlocked: bool,
    backgrounded_at: Option<Instant>,
    grace_period: Duration,
}

impl VaultSessionKeyring {
    /// Derives `K_db`, `K_cas`, and `SK_ingress` from `k_vault` using HKDF-SHA256
    /// and pins all secrets in `mlock()`ed private anonymous pages.
    pub fn unlock(vault_uuid: [u8; 16], k_vault: Zeroizing<[u8; 32]>) -> Self {
        let k_db_raw = derive_subkey(&k_vault, &vault_uuid, b"macrodoc.v2.sqlcipher.rawkey");
        let k_cas_raw = derive_subkey(&k_vault, &vault_uuid, b"macrodoc.v2.cas.master");
        let sk_ingress_raw = derive_subkey(&k_vault, &vault_uuid, b"macrodoc.v2.hpke.ingress");
        Self {
            vault_uuid,
            k_vault: MlockedKey32::from_bytes(*k_vault),
            k_db: MlockedKey32::from_bytes(*k_db_raw),
            k_cas: MlockedKey32::from_bytes(*k_cas_raw),
            sk_ingress: MlockedKey32::from_bytes(*sk_ingress_raw),
            unlocked: true,
            backgrounded_at: None,
            grace_period: UNLOCKED_APP_SWITCH_GRACE,
        }
    }

    pub fn vault_uuid(&self) -> [u8; 16] {
        self.vault_uuid
    }

    pub fn is_unlocked(&self) -> bool {
        self.unlocked
    }

    pub fn k_vault(&self) -> Result<&[u8; 32], KeystoreError> {
        if !self.unlocked {
            return Err(KeystoreError::VaultLocked);
        }
        Ok(self.k_vault.as_bytes())
    }

    pub fn k_db(&self) -> Result<&[u8; 32], KeystoreError> {
        if !self.unlocked {
            return Err(KeystoreError::VaultLocked);
        }
        Ok(self.k_db.as_bytes())
    }

    pub fn k_cas(&self) -> Result<&[u8; 32], KeystoreError> {
        if !self.unlocked {
            return Err(KeystoreError::VaultLocked);
        }
        Ok(self.k_cas.as_bytes())
    }

    pub fn sk_ingress(&self) -> Result<&[u8; 32], KeystoreError> {
        if !self.unlocked {
            return Err(KeystoreError::VaultLocked);
        }
        Ok(self.sk_ingress.as_bytes())
    }

    pub fn pk_ingress(&self) -> Result<[u8; 32], KeystoreError> {
        let sk = self.sk_ingress()?;
        Ok(HpkeKeypair::from_seed_ikm(sk).public_key_bytes())
    }

    /// Formats `SQLCipher` raw 256-bit HKDF hex key pragma value: `"x'<64_hex>'"`.
    pub fn sqlcipher_raw_key_pragma(&self) -> Result<Zeroizing<String>, KeystoreError> {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let k_db = self.k_db()?;
        let mut s = Zeroizing::new(String::with_capacity(68));
        s.push_str("x'");
        for &b in k_db {
            s.push(char::from(HEX[usize::from(b >> 4)]));
            s.push(char::from(HEX[usize::from(b & 0x0f)]));
        }
        s.push('\'');
        Ok(s)
    }

    /// Immediate `0 s` screen-lock zero-wipe (`< 5 ms`).
    pub fn on_screen_lock(&mut self) -> bool {
        self.unlocked = false;
        self.backgrounded_at = None;
        let z1 = self.k_vault.zero_wipe();
        let z2 = self.k_db.zero_wipe();
        let z3 = self.k_cas.zero_wipe();
        let z4 = self.sk_ingress.zero_wipe();
        z1 && z2 && z3 && z4
    }

    /// Records when the app switched to background while screen remained unlocked.
    pub fn on_unlocked_app_switch(&mut self, now: Instant) {
        if self.unlocked && self.backgrounded_at.is_none() {
            self.backgrounded_at = Some(now);
        }
    }

    /// Evaluates lock state on foreground resume or watchdog tick.
    ///
    /// - `screen_locked == true`: immediate `0 s` wipe.
    /// - `elapsed >= 15 s`: grace expired -> wipe and return `false`.
    /// - `elapsed < 15 s`: cancels background timer and keeps session unlocked (`true`).
    pub fn on_foreground_resume(&mut self, now: Instant, screen_locked: bool) -> bool {
        if screen_locked {
            self.on_screen_lock();
            return false;
        }
        if !self.unlocked {
            return false;
        }
        if let Some(bg) = self.backgrounded_at {
            if now.saturating_duration_since(bg) >= self.grace_period {
                self.on_screen_lock();
                return false;
            }
            self.backgrounded_at = None;
        }
        true
    }

    /// Evaluates elapsed unlocked background grace without clearing `backgrounded_at` if still in grace.
    pub fn check_background_grace(&mut self, now: Instant, screen_locked: bool) -> bool {
        if screen_locked {
            self.on_screen_lock();
            return false;
        }
        if !self.unlocked {
            return false;
        }
        if let Some(bg) = self.backgrounded_at
            && now.saturating_duration_since(bg) >= self.grace_period
        {
            self.on_screen_lock();
            return false;
        }
        true
    }

    /// Exposes volatile-read snapshots of `(K_vault, K_db, K_cas)` for zero-wipe verification.
    pub fn raw_memory_snapshots(&self) -> ([u8; 32], [u8; 32], [u8; 32]) {
        (
            self.k_vault.read_volatile_snapshot(),
            self.k_db.read_volatile_snapshot(),
            self.k_cas.read_volatile_snapshot(),
        )
    }
}

fn derive_subkey(ikm: &[u8; 32], salt: &[u8; 16], info: &[u8]) -> Zeroizing<[u8; 32]> {
    // RFC 5869 §2.2-2.3 single-block HKDF-SHA256 (L == HashLen == 32):
    // PRK = HMAC-SHA256(salt, ikm); OKM = T(1) = HMAC-SHA256(PRK, info || 0x01).
    let prk = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, salt), ikm);
    let mut ctx = hmac::Context::with_key(&hmac::Key::new(hmac::HMAC_SHA256, prk.as_ref()));
    ctx.update(info);
    ctx.update(&[0x01]);
    let tag = ctx.sign();
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(tag.as_ref());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ios_keychain_descriptor_omits_access_group_and_namespaces_vault() {
        let desc = IosKeychainDescriptor::for_vault(
            "0195a3b0-1111-7000-8000-abcdef012345",
            "kek_vault",
            HardwareKeyProtectionTier::WhenUnlocked,
        );
        assert_eq!(
            desc.service,
            "com.sealambda.macrodoc.v1.0195a3b0-1111-7000-8000-abcdef012345"
        );
        assert_eq!(desc.access_group, None);
        assert_eq!(
            desc.protection_class,
            "kSecAttrAccessibleWhenUnlockedThisDeviceOnly"
        );
    }

    #[test]
    fn afu_outbox_job_wrap_unwrap_and_deterministic_ingress_derivation() {
        let kek_outbox = [0x42u8; 32];
        let k_job = [0x91u8; 32];
        let wrapped = wrap_outbox_job_key(&kek_outbox, "job-01", &k_job).unwrap();
        assert_eq!(
            unwrap_outbox_job_key(&kek_outbox, "job-01", &wrapped)
                .unwrap()
                .as_ref(),
            &k_job
        );
        assert!(unwrap_outbox_job_key(&kek_outbox, "job-wrong", &wrapped).is_err());

        let r1 = VaultSessionKeyring::unlock([0x11u8; 16], Zeroizing::new([0xA7u8; 32]));
        let r2 = VaultSessionKeyring::unlock([0x11u8; 16], Zeroizing::new([0xA7u8; 32]));
        assert_eq!(r1.sk_ingress().unwrap(), r2.sk_ingress().unwrap());
        assert_eq!(r1.pk_ingress().unwrap(), r2.pk_ingress().unwrap());

        let expected = |label: &[u8]| {
            let mut key = [0u8; 32];
            Hkdf::<Sha256>::new(Some(&[0x11u8; 16]), &[0xA7u8; 32])
                .expand(label, &mut key)
                .unwrap();
            key
        };
        assert_eq!(
            r1.k_db().unwrap(),
            &expected(b"macrodoc.v2.sqlcipher.rawkey")
        );
        assert_eq!(r1.k_cas().unwrap(), &expected(b"macrodoc.v2.cas.master"));
        assert_eq!(
            r1.sk_ingress().unwrap(),
            &expected(b"macrodoc.v2.hpke.ingress")
        );
    }

    #[test]
    fn zero_sec_screen_lock_and_15s_app_switch_grace_lifecycle() {
        let uuid = [0x11u8; 16];
        let k_vault = Zeroizing::new([0xA7u8; 32]);
        let mut ring = VaultSessionKeyring::unlock(uuid, k_vault);

        let (v0, db0, cas0) = ring.raw_memory_snapshots();
        assert_ne!(v0, [0u8; 32]);
        assert_ne!(db0, [0u8; 32]);
        assert_ne!(cas0, [0u8; 32]);

        let t0 = Instant::now();
        ring.on_unlocked_app_switch(t0);

        // 10s unlocked app-switch survives cleanly
        assert!(ring.check_background_grace(t0 + Duration::from_secs(10), false));
        assert!(ring.is_unlocked());
        assert!(ring.on_foreground_resume(t0 + Duration::from_secs(10), false));
        assert!(ring.is_unlocked());

        // 16s unlocked app-switch zeroes cleanly
        ring.on_unlocked_app_switch(t0);
        assert!(!ring.on_foreground_resume(t0 + Duration::from_secs(16), false));
        assert!(!ring.is_unlocked());
        assert_eq!(
            ring.raw_memory_snapshots(),
            ([0u8; 32], [0u8; 32], [0u8; 32])
        );
        assert_eq!(ring.k_vault(), Err(KeystoreError::VaultLocked));
        assert_eq!(ring.sk_ingress(), Err(KeystoreError::VaultLocked));

        // 0s screen lock wipes in < 5 ms and reads back 0x00
        let mut ring2 = VaultSessionKeyring::unlock(uuid, Zeroizing::new([0x5Cu8; 32]));
        let start = Instant::now();
        assert!(ring2.on_screen_lock());
        let elapsed = start.elapsed();
        assert!(elapsed < Duration::from_millis(5), "wipe took {elapsed:?}");
        assert_eq!(
            ring2.raw_memory_snapshots(),
            ([0u8; 32], [0u8; 32], [0u8; 32])
        );
    }

    #[test]
    fn outbox_job_meta_hkdf_subkey_seals_opens_and_binds_job_id() {
        let k_job = [0x42u8; 32];
        let pt =
            br#"{"title":"Cafe","doc_date":"2026-12-16","tags":["macrodoc:ocr-review-needed"]}"#;
        let sealed = seal_outbox_job_meta(&k_job, "job-01", pt).unwrap();
        assert_eq!(open_outbox_job_meta(&k_job, "job-01", &sealed).unwrap(), pt);
        assert_eq!(
            open_outbox_job_meta(&k_job, "job-02", &sealed),
            Err(KeystoreError::UnwrapFailed)
        );
        assert_eq!(
            open_outbox_job_meta(&[0x43u8; 32], "job-01", &sealed),
            Err(KeystoreError::UnwrapFailed)
        );
        let mut tampered = sealed;
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert_eq!(
            open_outbox_job_meta(&k_job, "job-01", &tampered),
            Err(KeystoreError::UnwrapFailed)
        );
    }

    #[test]
    fn current_process_footprint_reports_live_memory_on_apple_and_linux() {
        #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
        {
            let bytes = current_process_footprint_bytes()
                .expect("platform must report live process footprint");
            assert!(bytes >= 64 * 1024, "unexpectedly small footprint: {bytes}");
        }
    }
}
