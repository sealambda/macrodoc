// SPDX-License-Identifier: MPL-2.0

//! Non-OpenSSL `SQLCipher` `SQLCIPHER_CRYPTO_CUSTOM` provider backed by `aws-lc-rs`
//! for Android (`aarch64-linux-android`) and Linux builds (zero `OpenSSL`).
//!
//! Apple targets (`macOS` / `iOS`) use `SQLCIPHER_CRYPTO_CC` (`CommonCrypto`), while
//! Android compiles SQLCipher 4.14.0 (`libsqlite3-sys 0.38.0`) with
//! `-DSQLCIPHER_CRYPTO_CUSTOM=macrodoc_sqlcipher_aws_lc_setup`.

#![expect(
    unsafe_code,
    reason = "SQLCipher C ABI SQLCIPHER_CRYPTO_CUSTOM callback vtable"
)]

use std::ffi::{CString, c_char, c_int, c_void};
use std::num::NonZeroU32;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::LazyLock;
use std::{ptr, slice};

use aws_lc_rs::cipher::{
    AES_256, AES_256_KEY_LEN, AES_CBC_IV_LEN, DecryptingKey, DecryptionContext, EncryptingKey,
    EncryptionContext, UnboundCipherKey,
};
use aws_lc_rs::{hmac, pbkdf2, rand};
use zeroize::Zeroizing;

/// Per-connection SQLCipher provider context caching expanded AES-256 keys and HMAC key
/// across 4 KiB SQLite page operations (`AGENTS.md §7`).
struct ProviderCtx {
    cipher_key_bytes: Zeroizing<[u8; AES_256_KEY_LEN]>,
    enc_key: Option<EncryptingKey>,
    dec_key: Option<DecryptingKey>,
    hmac_alg: c_int,
    hmac_key_bytes: Zeroizing<Vec<u8>>,
    hmac_key: Option<hmac::Key>,
}

impl ProviderCtx {
    fn new() -> Self {
        Self {
            cipher_key_bytes: Zeroizing::new([0u8; AES_256_KEY_LEN]),
            enc_key: None,
            dec_key: None,
            hmac_alg: -1,
            hmac_key_bytes: Zeroizing::new(Vec::new()),
            hmac_key: None,
        }
    }

    fn ensure_cipher_keys(&mut self, key_slice: &[u8]) -> bool {
        if self.enc_key.is_some()
            && self.dec_key.is_some()
            && self.cipher_key_bytes.as_slice() == key_slice
        {
            return true;
        }
        let Ok(u_enc) = UnboundCipherKey::new(&AES_256, key_slice) else {
            return false;
        };
        let Ok(enc) = EncryptingKey::cbc(u_enc) else {
            return false;
        };
        let Ok(u_dec) = UnboundCipherKey::new(&AES_256, key_slice) else {
            return false;
        };
        let Ok(dec) = DecryptingKey::cbc(u_dec) else {
            return false;
        };
        self.cipher_key_bytes.copy_from_slice(key_slice);
        self.enc_key = Some(enc);
        self.dec_key = Some(dec);
        true
    }

    fn ensure_hmac_key(
        &mut self,
        algorithm: c_int,
        alg: hmac::Algorithm,
        key: &[u8],
    ) -> &hmac::Key {
        if self.hmac_key.is_none()
            || self.hmac_alg != algorithm
            || self.hmac_key_bytes.as_slice() != key
        {
            self.hmac_alg = algorithm;
            self.hmac_key_bytes = Zeroizing::new(key.to_vec());
            self.hmac_key = Some(hmac::Key::new(alg, key));
        }
        self.hmac_key
            .get_or_insert_with(|| hmac::Key::new(alg, key))
    }
}

const SQLITE_OK: c_int = 0;
const SQLITE_ERROR: c_int = 1;
const CIPHER_DECRYPT: c_int = 0;
const CIPHER_ENCRYPT: c_int = 1;

/// Exact C ABI layout of `struct sqlcipher_provider` in `libsqlite3-sys 0.38.0`
/// (`sqlcipher/sqlite3.c:109373-109404`).
#[repr(C)]
pub struct SqlCipherProvider {
    pub init: Option<unsafe extern "C" fn() -> c_int>,
    pub shutdown: Option<unsafe extern "C" fn()>,
    pub get_provider_name: Option<unsafe extern "C" fn(ctx: *mut c_void) -> *const c_char>,
    pub add_random: Option<
        unsafe extern "C" fn(ctx: *mut c_void, buffer: *const c_void, length: c_int) -> c_int,
    >,
    pub random:
        Option<unsafe extern "C" fn(ctx: *mut c_void, buffer: *mut c_void, length: c_int) -> c_int>,
    pub hmac: Option<
        unsafe extern "C" fn(
            ctx: *mut c_void,
            algorithm: c_int,
            hmac_key: *const u8,
            key_sz: c_int,
            input: *const u8,
            in_sz: c_int,
            in2: *const u8,
            in2_sz: c_int,
            out: *mut u8,
        ) -> c_int,
    >,
    pub kdf: Option<
        unsafe extern "C" fn(
            ctx: *mut c_void,
            algorithm: c_int,
            pass: *const u8,
            pass_sz: c_int,
            salt: *const u8,
            salt_sz: c_int,
            workfactor: c_int,
            key_sz: c_int,
            key: *mut u8,
        ) -> c_int,
    >,
    pub cipher: Option<
        unsafe extern "C" fn(
            ctx: *mut c_void,
            mode: c_int,
            key: *const u8,
            key_sz: c_int,
            iv: *const u8,
            input: *const u8,
            in_sz: c_int,
            out: *mut u8,
        ) -> c_int,
    >,
    pub get_cipher: Option<unsafe extern "C" fn(ctx: *mut c_void) -> *const c_char>,
    pub get_key_sz: Option<unsafe extern "C" fn(ctx: *mut c_void) -> c_int>,
    pub get_iv_sz: Option<unsafe extern "C" fn(ctx: *mut c_void) -> c_int>,
    pub get_block_sz: Option<unsafe extern "C" fn(ctx: *mut c_void) -> c_int>,
    pub get_hmac_sz: Option<unsafe extern "C" fn(ctx: *mut c_void, algorithm: c_int) -> c_int>,
    pub ctx_init: Option<unsafe extern "C" fn(ctx: *mut *mut c_void) -> c_int>,
    pub ctx_free: Option<unsafe extern "C" fn(ctx: *mut *mut c_void) -> c_int>,
    pub fips_status: Option<unsafe extern "C" fn(ctx: *mut c_void) -> c_int>,
    pub get_provider_version: Option<unsafe extern "C" fn(ctx: *mut c_void) -> *const c_char>,
    pub next: *mut SqlCipherProvider,
}

#[inline]
fn to_sqlite_status(ok: bool) -> c_int {
    if ok { SQLITE_OK } else { SQLITE_ERROR }
}

fn catch_c(f: impl FnOnce()) -> c_int {
    to_sqlite_status(catch_unwind(AssertUnwindSafe(f)).is_ok())
}

fn valid_ptr_len(ptr_bytes: *const u8, len: c_int) -> bool {
    len == 0 || (len > 0 && !ptr_bytes.is_null())
}

fn ranges_overlap(a: *const u8, a_len: c_int, b: *const u8, b_len: c_int) -> bool {
    if a_len <= 0 || b_len <= 0 {
        return false;
    }
    let a_start = a.addr();
    let b_start = b.addr();
    let a_end = a_start.saturating_add(a_len as usize);
    let b_end = b_start.saturating_add(b_len as usize);
    a_start < b_end && b_start < a_end
}

unsafe fn slice_from_c<'a>(ptr_bytes: *const u8, len: c_int) -> Option<&'a [u8]> {
    if !valid_ptr_len(ptr_bytes, len) {
        return None;
    }
    if len == 0 {
        Some(&[])
    } else {
        // SAFETY: Caller verified non-null `ptr_bytes` of `len > 0` bytes for the call duration.
        Some(unsafe { slice::from_raw_parts(ptr_bytes, len as usize) })
    }
}

unsafe fn mut_slice_from_c<'a>(ptr_bytes: *mut u8, len: c_int) -> Option<&'a mut [u8]> {
    if !valid_ptr_len(ptr_bytes, len) {
        return None;
    }
    if len == 0 {
        Some(&mut [])
    } else {
        // SAFETY: Caller verified non-null `ptr_bytes` of `len > 0` writable bytes.
        Some(unsafe { slice::from_raw_parts_mut(ptr_bytes, len as usize) })
    }
}

fn map_hmac_alg(algorithm: c_int) -> Option<(hmac::Algorithm, c_int)> {
    match algorithm {
        0 => Some((hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, 20)),
        1 => Some((hmac::HMAC_SHA256, 32)),
        2 => Some((hmac::HMAC_SHA512, 64)),
        _ => None,
    }
}

fn map_pbkdf2_alg(algorithm: c_int) -> Option<pbkdf2::Algorithm> {
    match algorithm {
        0 => Some(pbkdf2::PBKDF2_HMAC_SHA1),
        1 => Some(pbkdf2::PBKDF2_HMAC_SHA256),
        2 => Some(pbkdf2::PBKDF2_HMAC_SHA512),
        _ => None,
    }
}

unsafe extern "C" fn provider_init() -> c_int {
    SQLITE_OK
}

unsafe extern "C" fn provider_shutdown() {}

unsafe extern "C" fn provider_name(_ctx: *mut c_void) -> *const c_char {
    c"aws-lc".as_ptr()
}

unsafe extern "C" fn provider_version(_ctx: *mut c_void) -> *const c_char {
    static VERSION: LazyLock<CString> = LazyLock::new(|| {
        CString::new(format!("AWS-LC {}", aws_lc_rs::awslc_version())).unwrap_or_default()
    });
    VERSION.as_ptr()
}

unsafe extern "C" fn provider_add_random(
    _ctx: *mut c_void,
    _buffer: *const c_void,
    _length: c_int,
) -> c_int {
    SQLITE_OK
}

unsafe extern "C" fn provider_random(
    _ctx: *mut c_void,
    buffer: *mut c_void,
    length: c_int,
) -> c_int {
    // SAFETY: SQLCipher passes a writable `buffer` of `length` bytes for the duration of the call.
    let Some(dst) = (unsafe { mut_slice_from_c(buffer.cast(), length) }) else {
        return SQLITE_ERROR;
    };
    to_sqlite_status(rand::fill(dst).is_ok())
}

unsafe extern "C" fn provider_hmac(
    ctx: *mut c_void,
    algorithm: c_int,
    hmac_key: *const u8,
    key_sz: c_int,
    in1: *const u8,
    in1_sz: c_int,
    in2: *const u8,
    in2_sz: c_int,
    out: *mut u8,
) -> c_int {
    if in1.is_null() || out.is_null() {
        return SQLITE_ERROR;
    }
    let Some((alg, _)) = map_hmac_alg(algorithm) else {
        return SQLITE_ERROR;
    };
    // SAFETY: SQLCipher passes valid read-only `hmac_key` of `key_sz` bytes.
    let Some(key) = (unsafe { slice_from_c(hmac_key, key_sz) }) else {
        return SQLITE_ERROR;
    };
    // SAFETY: SQLCipher passes valid read-only `in1` of `in1_sz` bytes.
    let Some(s1) = (unsafe { slice_from_c(in1, in1_sz) }) else {
        return SQLITE_ERROR;
    };
    // SAFETY: SQLCipher passes valid read-only `in2` of `in2_sz` bytes (or len == 0).
    let Some(s2) = (unsafe { slice_from_c(in2, in2_sz) }) else {
        return SQLITE_ERROR;
    };

    catch_c(|| {
        // SAFETY: `ctx` is either null or the `ProviderCtx` allocated by `provider_ctx_init` for this connection.
        let mut h = if let Some(state) = unsafe { ctx.cast::<ProviderCtx>().as_mut() } {
            hmac::Context::with_key(state.ensure_hmac_key(algorithm, alg, key))
        } else {
            hmac::Context::with_key(&hmac::Key::new(alg, key))
        };
        h.update(s1);
        h.update(s2);
        let tag = h.sign();
        let bytes = tag.as_ref();
        // SAFETY: SQLCipher allocates `out` with at least `get_hmac_sz(algorithm)` bytes.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len()) };
    })
}

unsafe extern "C" fn provider_kdf(
    _ctx: *mut c_void,
    algorithm: c_int,
    pass: *const u8,
    pass_sz: c_int,
    salt: *const u8,
    salt_sz: c_int,
    workfactor: c_int,
    key_sz: c_int,
    key_out: *mut u8,
) -> c_int {
    if ranges_overlap(pass, pass_sz, key_out, key_sz)
        || ranges_overlap(salt, salt_sz, key_out, key_sz)
    {
        return SQLITE_ERROR;
    }
    let Some(alg) = map_pbkdf2_alg(algorithm) else {
        return SQLITE_ERROR;
    };
    let Some(iters) = u32::try_from(workfactor).ok().and_then(NonZeroU32::new) else {
        return SQLITE_ERROR;
    };
    // SAFETY: SQLCipher passes valid read-only `pass` of `pass_sz` bytes.
    let Some(pass) = (unsafe { slice_from_c(pass, pass_sz) }) else {
        return SQLITE_ERROR;
    };
    // SAFETY: SQLCipher passes valid read-only `salt` of `salt_sz` bytes.
    let Some(salt) = (unsafe { slice_from_c(salt, salt_sz) }) else {
        return SQLITE_ERROR;
    };
    // SAFETY: SQLCipher passes valid writable `key_out` of `key_sz` bytes disjoint from inputs.
    let Some(dst) = (unsafe { mut_slice_from_c(key_out, key_sz) }) else {
        return SQLITE_ERROR;
    };

    let rc = catch_c(|| pbkdf2::derive(alg, iters, salt, pass, dst));
    if rc != SQLITE_OK {
        dst.fill(0);
    }
    rc
}

unsafe extern "C" fn provider_cipher(
    ctx: *mut c_void,
    mode: c_int,
    key: *const u8,
    key_len: c_int,
    iv: *const u8,
    input: *const u8,
    in_sz: c_int,
    out: *mut u8,
) -> c_int {
    if !matches!(mode, CIPHER_DECRYPT | CIPHER_ENCRYPT)
        || key_len != AES_256_KEY_LEN as c_int
        || key.is_null()
        || iv.is_null()
        || !valid_ptr_len(input, in_sz)
        || !valid_ptr_len(out, in_sz)
        || in_sz % 16 != 0
        || ranges_overlap(key, key_len, out, in_sz)
        || ranges_overlap(iv, AES_CBC_IV_LEN as c_int, out, in_sz)
    {
        return SQLITE_ERROR;
    }
    if in_sz == 0 {
        return SQLITE_OK;
    }

    // SAFETY: `input` and `out` are validated for `in_sz` bytes (`ptr::copy` permits overlap).
    unsafe { ptr::copy(input, out, in_sz as usize) };
    // SAFETY: `key` is non-null, disjoint from `out`, and `AES_256_KEY_LEN` bytes long.
    let key_slice = unsafe { slice::from_raw_parts(key, AES_256_KEY_LEN) };
    // SAFETY: `iv` is non-null, disjoint from `out`, and `AES_CBC_IV_LEN` bytes long.
    let iv_arr = unsafe { iv.cast::<[u8; AES_CBC_IV_LEN]>().read_unaligned() };
    // SAFETY: `out` is non-null and writable for `in_sz` bytes.
    let out_slice = unsafe { slice::from_raw_parts_mut(out, in_sz as usize) };

    let mut ok = false;
    let rc = catch_c(|| {
        // SAFETY: `ctx` is either null or the `ProviderCtx` created by `provider_ctx_init`.
        if let Some(state) = unsafe { ctx.cast::<ProviderCtx>().as_mut() } {
            if state.ensure_cipher_keys(key_slice) {
                ok = match (mode, state.enc_key.as_ref(), state.dec_key.as_ref()) {
                    (CIPHER_ENCRYPT, Some(enc), _) => enc
                        .less_safe_encrypt(out_slice, EncryptionContext::Iv128(iv_arr.into()))
                        .is_ok(),
                    (CIPHER_DECRYPT, _, Some(dec)) => dec
                        .decrypt(out_slice, DecryptionContext::Iv128(iv_arr.into()))
                        .is_ok(),
                    _ => false,
                };
            }
        } else {
            ok = UnboundCipherKey::new(&AES_256, key_slice)
                .and_then(|unbound| {
                    if mode == CIPHER_ENCRYPT {
                        EncryptingKey::cbc(unbound)?
                            .less_safe_encrypt(out_slice, EncryptionContext::Iv128(iv_arr.into()))
                            .map(drop)
                    } else {
                        DecryptingKey::cbc(unbound)?
                            .decrypt(out_slice, DecryptionContext::Iv128(iv_arr.into()))
                            .map(drop)
                    }
                })
                .is_ok();
        }
    });

    if rc != SQLITE_OK || !ok {
        out_slice.fill(0);
        return SQLITE_ERROR;
    }
    SQLITE_OK
}

unsafe extern "C" fn provider_get_cipher(_ctx: *mut c_void) -> *const c_char {
    c"aes-256-cbc".as_ptr()
}

unsafe extern "C" fn provider_key_sz(_ctx: *mut c_void) -> c_int {
    AES_256_KEY_LEN as c_int
}

unsafe extern "C" fn provider_iv_sz(_ctx: *mut c_void) -> c_int {
    AES_CBC_IV_LEN as c_int
}

unsafe extern "C" fn provider_block_sz(_ctx: *mut c_void) -> c_int {
    16
}

unsafe extern "C" fn provider_hmac_sz(_ctx: *mut c_void, algorithm: c_int) -> c_int {
    map_hmac_alg(algorithm).map_or(SQLITE_ERROR, |(_, sz)| sz)
}

unsafe extern "C" fn provider_ctx_init(ctx: *mut *mut c_void) -> c_int {
    if ctx.is_null() {
        return SQLITE_ERROR;
    }
    catch_c(|| {
        let boxed = Box::new(ProviderCtx::new());
        // SAFETY: Caller passes writable context pointer slot; freed via `provider_ctx_free`.
        unsafe { *ctx = Box::into_raw(boxed).cast() };
    })
}

unsafe extern "C" fn provider_ctx_free(ctx: *mut *mut c_void) -> c_int {
    if ctx.is_null() {
        return SQLITE_OK;
    }
    catch_c(|| {
        // SAFETY: Pointer was created by `Box::into_raw` in `provider_ctx_init` (or is null).
        let raw = unsafe { *ctx };
        if !raw.is_null() {
            // SAFETY: `raw` was allocated by `Box::into_raw` in `provider_ctx_init` and is freed once.
            drop(unsafe { Box::from_raw(raw.cast::<ProviderCtx>()) });
            // SAFETY: `ctx` was checked non-null at function entry.
            unsafe { *ctx = ptr::null_mut() };
        }
    })
}

unsafe extern "C" fn provider_fips_status(_ctx: *mut c_void) -> c_int {
    0
}

/// SQLCipher `SQLCIPHER_CRYPTO_CUSTOM` entry point invoked by SQLCipher C initialization
/// when compiled with `-DSQLCIPHER_CRYPTO_CUSTOM=macrodoc_sqlcipher_aws_lc_setup`.
///
/// # Safety
/// `p` must point to a valid writable `SqlCipherProvider` struct allocated by SQLCipher.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn macrodoc_sqlcipher_aws_lc_setup(p: *mut SqlCipherProvider) -> c_int {
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: Caller passes either null or a valid writable `SqlCipherProvider` struct.
        let Some(slot) = (unsafe { p.as_mut() }) else {
            return SQLITE_ERROR;
        };
        *slot = SqlCipherProvider {
            init: Some(provider_init),
            shutdown: Some(provider_shutdown),
            get_provider_name: Some(provider_name),
            add_random: Some(provider_add_random),
            random: Some(provider_random),
            hmac: Some(provider_hmac),
            kdf: Some(provider_kdf),
            cipher: Some(provider_cipher),
            get_cipher: Some(provider_get_cipher),
            get_key_sz: Some(provider_key_sz),
            get_iv_sz: Some(provider_iv_sz),
            get_block_sz: Some(provider_block_sz),
            get_hmac_sz: Some(provider_hmac_sz),
            ctx_init: Some(provider_ctx_init),
            ctx_free: Some(provider_ctx_free),
            fips_status: Some(provider_fips_status),
            get_provider_version: Some(provider_version),
            next: ptr::null_mut(),
        };
        SQLITE_OK
    }))
    .unwrap_or(SQLITE_ERROR)
}

/// Ensures the linker retains `macrodoc_sqlcipher_aws_lc_setup` when `macrodoc-vault`
/// is linked into `cdylib` or static iOS/Android FFI targets.
pub fn ensure_custom_provider_linked() -> usize {
    macrodoc_sqlcipher_aws_lc_setup as *const () as usize
}

#[cfg(test)]
mod tests {
    use std::ffi::CStr;

    use super::*;

    fn init_test_provider() -> SqlCipherProvider {
        // SAFETY: `SqlCipherProvider` is a C struct of `Option<fn>` and raw pointer fields (all-zeros is valid).
        let mut p: SqlCipherProvider = unsafe { std::mem::zeroed() };
        // SAFETY: `&mut p` is a valid writable `SqlCipherProvider`.
        let rc = unsafe { macrodoc_sqlcipher_aws_lc_setup(&mut p) };
        assert_eq!(rc, SQLITE_OK);
        p
    }

    #[test]
    fn custom_aws_lc_sqlcipher_provider_callbacks_roundtrip() {
        assert_ne!(ensure_custom_provider_linked(), 0);
        let p = init_test_provider();

        // SAFETY: `get_provider_name` returns a static NUL-terminated string.
        let name_ptr = unsafe { (p.get_provider_name.unwrap())(ptr::null_mut()) };
        // SAFETY: `name_ptr` is a static NUL-terminated C string from `provider_name`.
        let name = unsafe { CStr::from_ptr(name_ptr) };
        assert_eq!(name.to_str().unwrap(), "aws-lc");
        // SAFETY: Pure constant-return C callbacks accept null context.
        assert_eq!(unsafe { (p.get_key_sz.unwrap())(ptr::null_mut()) }, 32);
        // SAFETY: Pure constant-return C callback accepts null context.
        assert_eq!(unsafe { (p.get_iv_sz.unwrap())(ptr::null_mut()) }, 16);
        // SAFETY: Pure constant-return C callback accepts null context.
        assert_eq!(unsafe { (p.get_block_sz.unwrap())(ptr::null_mut()) }, 16);
        // SAFETY: Pure constant-return C callback accepts null context.
        assert_eq!(unsafe { (p.get_hmac_sz.unwrap())(ptr::null_mut(), 2) }, 64);

        let mut rnd = [0u8; 32];
        // SAFETY: `rnd` is a valid 32-byte writable buffer.
        let rc = unsafe { (p.random.unwrap())(ptr::null_mut(), rnd.as_mut_ptr().cast(), 32) };
        assert_eq!(rc, SQLITE_OK);

        let key = [0x42u8; 32];
        let iv = [0x11u8; 16];
        let pt = [0x7Au8; 64];
        let mut ct = [0u8; 64];
        let mut dec = [0u8; 64];

        // SAFETY: Valid disjoint stack buffers of exact lengths 32/16/64.
        let enc_rc = unsafe {
            (p.cipher.unwrap())(
                ptr::null_mut(),
                CIPHER_ENCRYPT,
                key.as_ptr(),
                32,
                iv.as_ptr(),
                pt.as_ptr(),
                64,
                ct.as_mut_ptr(),
            )
        };
        assert_eq!(enc_rc, SQLITE_OK);
        assert_ne!(ct, pt);
        // SAFETY: Valid disjoint stack buffers of exact lengths 32/16/64.
        let dec_rc = unsafe {
            (p.cipher.unwrap())(
                ptr::null_mut(),
                CIPHER_DECRYPT,
                key.as_ptr(),
                32,
                iv.as_ptr(),
                ct.as_ptr(),
                64,
                dec.as_mut_ptr(),
            )
        };
        assert_eq!(dec_rc, SQLITE_OK);
        assert_eq!(dec, pt);

        let mut derived = [0u8; 32];
        // SAFETY: Valid disjoint password, salt, and 32-byte output buffers.
        let kdf_rc = unsafe {
            (p.kdf.unwrap())(
                ptr::null_mut(),
                2,
                b"pass".as_ptr(),
                4,
                b"salt123456789012".as_ptr(),
                16,
                1,
                32,
                derived.as_mut_ptr(),
            )
        };
        assert_eq!(kdf_rc, SQLITE_OK);
        assert_ne!(derived, [0u8; 32]);

        let mut tag = [0u8; 64];
        // SAFETY: Valid key, input buffers, and 64-byte SHA-512 HMAC output buffer.
        let hmac_rc = unsafe {
            (p.hmac.unwrap())(
                ptr::null_mut(),
                2,
                key.as_ptr(),
                32,
                pt.as_ptr(),
                64,
                iv.as_ptr(),
                16,
                tag.as_mut_ptr(),
            )
        };
        assert_eq!(hmac_rc, SQLITE_OK);
        assert_ne!(tag, [0u8; 64]);
    }

    #[test]
    fn custom_aws_lc_sqlcipher_provider_cached_ctx_roundtrip() {
        let p = init_test_provider();
        let key = [0x42u8; 32];
        let key2 = [0x99u8; 32];
        let iv = [0x11u8; 16];
        let pt = [0x7Au8; 64];

        let mut ctx_ptr: *mut c_void = ptr::null_mut();
        // SAFETY: `&mut ctx_ptr` is a valid writable slot for `provider_ctx_init`.
        assert_eq!(unsafe { (p.ctx_init.unwrap())(&mut ctx_ptr) }, SQLITE_OK);
        assert!(!ctx_ptr.is_null());
        let mut outputs = Vec::new();
        for active_key in [&key, &key, &key2] {
            let mut ct_ctx = [0u8; 64];
            let mut dec_ctx = [0u8; 64];
            // SAFETY: Valid `ctx_ptr` and disjoint 32/16/64-byte stack buffers.
            let enc_rc = unsafe {
                (p.cipher.unwrap())(
                    ctx_ptr,
                    CIPHER_ENCRYPT,
                    active_key.as_ptr(),
                    32,
                    iv.as_ptr(),
                    pt.as_ptr(),
                    64,
                    ct_ctx.as_mut_ptr(),
                )
            };
            assert_eq!(enc_rc, SQLITE_OK);
            // SAFETY: Valid `ctx_ptr` and disjoint 32/16/64-byte stack buffers.
            let dec_rc = unsafe {
                (p.cipher.unwrap())(
                    ctx_ptr,
                    CIPHER_DECRYPT,
                    active_key.as_ptr(),
                    32,
                    iv.as_ptr(),
                    ct_ctx.as_ptr(),
                    64,
                    dec_ctx.as_mut_ptr(),
                )
            };
            assert_eq!(dec_rc, SQLITE_OK);
            assert_eq!(dec_ctx, pt);
            let mut h_tag = [0u8; 64];
            // SAFETY: Valid `ctx_ptr`, inputs, and 64-byte HMAC output buffer.
            let hmac_rc = unsafe {
                (p.hmac.unwrap())(
                    ctx_ptr,
                    2,
                    active_key.as_ptr(),
                    32,
                    pt.as_ptr(),
                    64,
                    iv.as_ptr(),
                    16,
                    h_tag.as_mut_ptr(),
                )
            };
            assert_eq!(hmac_rc, SQLITE_OK);
            assert_ne!(h_tag, [0u8; 64]);
            outputs.push((ct_ctx, h_tag));
        }
        // The context caches its keys, so a new key must replace both the cipher and the HMAC key.
        assert_eq!(outputs[0], outputs[1]);
        assert_ne!(outputs[1].0, outputs[2].0);
        assert_ne!(outputs[1].1, outputs[2].1);
        // SAFETY: `&mut ctx_ptr` holds the context initialized above and is freed once.
        assert_eq!(unsafe { (p.ctx_free.unwrap())(&mut ctx_ptr) }, SQLITE_OK);
        assert!(ctx_ptr.is_null());
    }

    fn hex<const N: usize>(digits: &str) -> [u8; N] {
        assert_eq!(digits.len(), N * 2);
        std::array::from_fn(|i| u8::from_str_radix(&digits[i * 2..i * 2 + 2], 16).unwrap())
    }

    // Without a context and with one, because the provider has a separate code path for each.
    fn for_each_ctx(p: &SqlCipherProvider, check: impl Fn(*mut c_void)) {
        check(ptr::null_mut());
        let mut ctx: *mut c_void = ptr::null_mut();
        // SAFETY: `&mut ctx` is a valid writable slot for `provider_ctx_init`.
        assert_eq!(unsafe { (p.ctx_init.unwrap())(&mut ctx) }, SQLITE_OK);
        check(ctx);
        // SAFETY: `&mut ctx` holds the context initialized above and is freed once.
        assert_eq!(unsafe { (p.ctx_free.unwrap())(&mut ctx) }, SQLITE_OK);
    }

    #[test]
    fn cipher_matches_nist_sp_800_38a_cbc_aes256() {
        // NIST SP 800-38A, F.2.5 (encrypt) and F.2.6 (decrypt).
        let key: [u8; 32] = hex("603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4");
        let iv: [u8; 16] = hex("000102030405060708090a0b0c0d0e0f");
        let plaintext: [u8; 64] = hex(concat!(
            "6bc1bee22e409f96e93d7e117393172a",
            "ae2d8a571e03ac9c9eb76fac45af8e51",
            "30c81c46a35ce411e5fbc1191a0a52ef",
            "f69f2445df4f9b17ad2b417be66c3710",
        ));
        let ciphertext: [u8; 64] = hex(concat!(
            "f58c4c04d6e5f1ba779eabfb5f7bfbd6",
            "9cfc4e967edb808d679f777bc6702c7d",
            "39f23369a9d9bacfa530e26304231461",
            "b2eb05e2c39be9fcda6c19078c6a9d1b",
        ));
        let p = init_test_provider();
        for_each_ctx(&p, |ctx| {
            for (mode, input, expected) in [
                (CIPHER_ENCRYPT, &plaintext, &ciphertext),
                (CIPHER_DECRYPT, &ciphertext, &plaintext),
            ] {
                let mut out = [0u8; 64];
                // SAFETY: `ctx` is null or initialized; the buffers are disjoint, 32/16/64 bytes.
                let rc = unsafe {
                    (p.cipher.unwrap())(
                        ctx,
                        mode,
                        key.as_ptr(),
                        32,
                        iv.as_ptr(),
                        input.as_ptr(),
                        64,
                        out.as_mut_ptr(),
                    )
                };
                assert_eq!(rc, SQLITE_OK);
                assert_eq!(&out, expected);
            }
        });
    }

    #[test]
    fn hmac_matches_rfc_4231_sha512() {
        // RFC 4231, test case 2. SQLCipher passes the input in two parts, so the test does too.
        let key = b"Jefe";
        let (in1, in2) = (b"what do ya want ", b"for nothing?");
        let expected: [u8; 64] = hex(concat!(
            "164b7a7bfcf819e2e395fbe73b56e0a387bd64222e831fd610270cd7ea250554",
            "9758bf75c05a994a6d034f65f8f0e6fdcaeab1a34d4a6b4b636e070a38bce737",
        ));
        let p = init_test_provider();
        for_each_ctx(&p, |ctx| {
            let mut tag = [0u8; 64];
            // SAFETY: `ctx` is null or initialized; the lengths match; `tag` holds SHA-512 output.
            let rc = unsafe {
                (p.hmac.unwrap())(
                    ctx,
                    2,
                    key.as_ptr(),
                    key.len() as c_int,
                    in1.as_ptr(),
                    in1.len() as c_int,
                    in2.as_ptr(),
                    in2.len() as c_int,
                    tag.as_mut_ptr(),
                )
            };
            assert_eq!(rc, SQLITE_OK);
            assert_eq!(tag, expected);
        });
    }

    #[test]
    fn kdf_matches_pbkdf2_vectors() {
        // Algorithm 1: RFC 7914, section 11. Algorithm 2 is the SQLCipher default and has no RFC
        // vector, so Python's `hashlib.pbkdf2_hmac` supplied the values. SQLCipher derives its HMAC
        // key with two iterations.
        let vectors: [(c_int, &[u8], c_int, Vec<u8>); 3] = [
            (
                1,
                b"passwd",
                1,
                hex::<64>(concat!(
                    "55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc",
                    "49ca9cccf179b645991664b39d77ef317c71b845b1e30bd509112041d3a19783",
                ))
                .to_vec(),
            ),
            (
                2,
                b"password",
                1,
                hex::<32>("867f70cf1ade02cff3752599a3a53dc4af34c7a669815ae5d513554e1c8cf252")
                    .to_vec(),
            ),
            (
                2,
                b"password",
                2,
                hex::<32>("e1d9c16aa681708a45f5c7c4e215ceb66e011a2e9f0040713f18aefdb866d53c")
                    .to_vec(),
            ),
        ];
        let p = init_test_provider();
        for (algorithm, password, iterations, expected) in vectors {
            let mut derived = vec![0u8; expected.len()];
            // SAFETY: Valid disjoint password, salt, and output buffers with matching lengths.
            let rc = unsafe {
                (p.kdf.unwrap())(
                    ptr::null_mut(),
                    algorithm,
                    password.as_ptr(),
                    password.len() as c_int,
                    b"salt".as_ptr(),
                    4,
                    iterations,
                    derived.len() as c_int,
                    derived.as_mut_ptr(),
                )
            };
            assert_eq!(rc, SQLITE_OK);
            assert_eq!(derived, expected);
        }
    }

    #[test]
    fn sqlcipher_provider_c_abi_layout_matches_sqlcipher_4_14() {
        let ptr_sz = size_of::<*const c_void>();
        assert_eq!(
            size_of::<SqlCipherProvider>(),
            18 * ptr_sz,
            "struct sqlcipher_provider in libsqlite3-sys 0.38.0 / SQLCipher 4.14.0 has 18 pointer fields"
        );
        assert_eq!(align_of::<SqlCipherProvider>(), align_of::<*const c_void>());
        assert_eq!(std::mem::offset_of!(SqlCipherProvider, init), 0);
        assert_eq!(std::mem::offset_of!(SqlCipherProvider, cipher), 7 * ptr_sz);
        assert_eq!(
            std::mem::offset_of!(SqlCipherProvider, ctx_init),
            13 * ptr_sz
        );
        assert_eq!(std::mem::offset_of!(SqlCipherProvider, next), 17 * ptr_sz);
    }
}
