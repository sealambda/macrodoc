// SPDX-License-Identifier: MPL-2.0

//! RFC 9180 streaming HPKE (`DHKEM(X25519, HKDF-SHA256)`, `HKDF-SHA256`, `ChaCha20Poly1305`)
//! ingress sealing from POSIX `fd` / `File` in 64 KiB constant-RAM chunks (`RFC 9180`).

use std::fs::File;
use std::io::{Read, Write};

use hpke::aead::ChaCha20Poly1305;
use hpke::kdf::HkdfSha256;
use hpke::kem::X25519HkdfSha256;
use hpke::{
    Deserializable, Kem as KemTrait, OpModeR, OpModeS, Serializable, setup_receiver, setup_sender,
};
use thiserror::Error;
use zeroize::Zeroizing;

const HPKE_MAGIC: &[u8; 8] = b"MDOCHPK1";
const HPKE_INFO: &[u8] = b"macrodoc.v1.hpke.ingress";
const HPKE_CHUNK_LEN: usize = 65_536;

type Kem = X25519HkdfSha256;
type Aead = ChaCha20Poly1305;
type Kdf = HkdfSha256;

#[derive(Debug, Error)]
pub enum HpkeSealError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid X25519 public key or HPKE failure")]
    HpkeFailed,
    #[error("invalid MDOCHPK1 framing")]
    InvalidFraming,
}

/// X25519 ingress keypair (`PK_ingress` resides unencrypted in `staged_ingress/pk_ingress.pub`;
/// `SK_ingress` lives exclusively inside locked `vault/`).
pub struct HpkeKeypair {
    sk: <Kem as KemTrait>::PrivateKey,
    pk: <Kem as KemTrait>::PublicKey,
}

impl HpkeKeypair {
    pub fn generate() -> Self {
        let (sk, pk) = Kem::gen_keypair();
        Self { sk, pk }
    }

    pub fn from_seed_ikm(ikm: &[u8]) -> Self {
        let (sk, pk) = Kem::derive_keypair(ikm);
        Self { sk, pk }
    }

    pub fn public_key_bytes(&self) -> [u8; 32] {
        let b = self.pk.to_bytes();
        let mut out = [0u8; 32];
        out.copy_from_slice(&b);
        out
    }

    /// Decrypts a framed `MDOCHPK1` byte stream back to plaintext, requiring an authenticated EOF chunk.
    pub fn open_stream(&self, sealed: &[u8]) -> Result<Vec<u8>, HpkeSealError> {
        if sealed.len() < 8 + 32 || &sealed[..8] != HPKE_MAGIC {
            return Err(HpkeSealError::InvalidFraming);
        }
        let enc = <Kem as KemTrait>::EncappedKey::from_bytes(&sealed[8..40])
            .map_err(|_| HpkeSealError::HpkeFailed)?;
        let mut ctx = setup_receiver::<Aead, Kdf, Kem>(&OpModeR::Base, &self.sk, &enc, HPKE_INFO)
            .map_err(|_| HpkeSealError::HpkeFailed)?;

        const AEAD_TAG_LEN: usize = 16;
        let mut pos = 40usize;
        let mut out = Vec::new();
        let mut chunk_idx = 0u32;
        let mut saw_final = false;
        while pos + 4 <= sealed.len() {
            let ct_len = u32::from_be_bytes([
                sealed[pos],
                sealed[pos + 1],
                sealed[pos + 2],
                sealed[pos + 3],
            ]) as usize;
            pos += 4;
            if ct_len == 0 && pos == sealed.len() {
                if !saw_final {
                    return Err(HpkeSealError::InvalidFraming);
                }
                return Ok(out);
            }
            if saw_final || ct_len < AEAD_TAG_LEN || pos + ct_len > sealed.len() {
                return Err(HpkeSealError::InvalidFraming);
            }
            let is_final = ct_len == AEAD_TAG_LEN;
            let mut aad = [0u8; 5];
            aad[..4].copy_from_slice(&chunk_idx.to_be_bytes());
            aad[4] = u8::from(is_final);
            let pt = ctx
                .open(&sealed[pos..pos + ct_len], &aad)
                .map_err(|_| HpkeSealError::HpkeFailed)?;
            if is_final {
                if !pt.is_empty() {
                    return Err(HpkeSealError::InvalidFraming);
                }
                saw_final = true;
            } else {
                out.extend_from_slice(&pt);
            }
            pos += ct_len;
            chunk_idx = chunk_idx
                .checked_add(1)
                .ok_or(HpkeSealError::InvalidFraming)?;
        }
        Err(HpkeSealError::InvalidFraming)
    }

    /// Constant-RAM streaming `MDOCHPK1` decryption from any `Read` to any `Write` in 64 KiB chunks,
    /// enforcing a hard `max_bytes` plaintext ceiling, authenticated EOF, and per-chunk zeroization.
    pub fn open_stream_hpke<R: Read, W: Write>(
        &self,
        src: &mut R,
        dst: &mut W,
        max_bytes: u64,
    ) -> Result<u64, HpkeSealError> {
        let mut hdr = [0u8; 40];
        src.read_exact(&mut hdr)?;
        if &hdr[..8] != HPKE_MAGIC {
            return Err(HpkeSealError::InvalidFraming);
        }
        let enc = <Kem as KemTrait>::EncappedKey::from_bytes(&hdr[8..40])
            .map_err(|_| HpkeSealError::HpkeFailed)?;
        let mut ctx = setup_receiver::<Aead, Kdf, Kem>(&OpModeR::Base, &self.sk, &enc, HPKE_INFO)
            .map_err(|_| HpkeSealError::HpkeFailed)?;

        const AEAD_TAG_LEN: usize = 16;
        let mut written = 0u64;
        let mut len_buf = [0u8; 4];
        let mut chunk_buf = vec![0u8; HPKE_CHUNK_LEN + 64];
        let mut chunk_idx = 0u32;
        let mut saw_final = false;
        loop {
            src.read_exact(&mut len_buf)?;
            let ct_len = u32::from_be_bytes(len_buf) as usize;
            if ct_len == 0 {
                if !saw_final {
                    return Err(HpkeSealError::InvalidFraming);
                }
                let mut trailing = [0u8; 1];
                if src.read(&mut trailing)? != 0 {
                    return Err(HpkeSealError::InvalidFraming);
                }
                return Ok(written);
            }
            if saw_final || ct_len < AEAD_TAG_LEN || ct_len > chunk_buf.len() {
                return Err(HpkeSealError::InvalidFraming);
            }
            src.read_exact(&mut chunk_buf[..ct_len])?;
            let is_final = ct_len == AEAD_TAG_LEN;
            let mut aad = [0u8; 5];
            aad[..4].copy_from_slice(&chunk_idx.to_be_bytes());
            aad[4] = u8::from(is_final);
            let pt = Zeroizing::new(
                ctx.open(&chunk_buf[..ct_len], &aad)
                    .map_err(|_| HpkeSealError::HpkeFailed)?,
            );
            if is_final {
                if !pt.is_empty() {
                    return Err(HpkeSealError::InvalidFraming);
                }
                saw_final = true;
            } else {
                let next_written = written
                    .checked_add(pt.len() as u64)
                    .ok_or(HpkeSealError::InvalidFraming)?;
                if next_written > max_bytes {
                    return Err(HpkeSealError::InvalidFraming);
                }
                dst.write_all(&pt)?;
                written = next_written;
            }
            chunk_idx = chunk_idx
                .checked_add(1)
                .ok_or(HpkeSealError::InvalidFraming)?;
        }
    }
}

/// Streams plaintext from `src` to `dst` in 64 KiB RFC 9180 HPKE chunks using `< 256 KiB` heap.
pub fn seal_fd_hpke(
    src: &mut File,
    pk_bytes: &[u8; 32],
    dst: &mut File,
) -> Result<u64, HpkeSealError> {
    let pk = <Kem as KemTrait>::PublicKey::from_bytes(pk_bytes)
        .map_err(|_| HpkeSealError::HpkeFailed)?;
    let (enc, mut ctx) = setup_sender::<Aead, Kdf, Kem>(&OpModeS::Base, &pk, HPKE_INFO)
        .map_err(|_| HpkeSealError::HpkeFailed)?;

    let mut written: u64 = 0;
    dst.write_all(HPKE_MAGIC)?;
    let enc_bytes = enc.to_bytes();
    dst.write_all(&enc_bytes)?;
    written += (HPKE_MAGIC.len() + enc_bytes.len()) as u64;

    let mut buf = vec![0u8; HPKE_CHUNK_LEN];
    let mut chunk_idx = 0u32;
    loop {
        let n = read_full_or_eof(src, &mut buf)?;
        if n == 0 {
            break;
        }
        let mut aad = [0u8; 5];
        aad[..4].copy_from_slice(&chunk_idx.to_be_bytes());
        aad[4] = 0;
        let ct = ctx
            .seal(&buf[..n], &aad)
            .map_err(|_| HpkeSealError::HpkeFailed)?;
        let len_u32 = u32::try_from(ct.len()).map_err(|_| HpkeSealError::InvalidFraming)?;
        dst.write_all(&len_u32.to_be_bytes())?;
        dst.write_all(&ct)?;
        written += (4 + ct.len()) as u64;
        chunk_idx = chunk_idx
            .checked_add(1)
            .ok_or(HpkeSealError::InvalidFraming)?;
    }
    // Authenticated empty final chunk (`is_final = 1`) prevents truncation + forged `00000000` EOF attacks.
    let mut final_aad = [0u8; 5];
    final_aad[..4].copy_from_slice(&chunk_idx.to_be_bytes());
    final_aad[4] = 1;
    let final_ct = ctx
        .seal(&[], &final_aad)
        .map_err(|_| HpkeSealError::HpkeFailed)?;
    let final_len = u32::try_from(final_ct.len()).map_err(|_| HpkeSealError::InvalidFraming)?;
    dst.write_all(&final_len.to_be_bytes())?;
    dst.write_all(&final_ct)?;
    written += (4 + final_ct.len()) as u64;
    // End-of-stream zero-length terminator marker
    dst.write_all(&0u32.to_be_bytes())?;
    written += 4;
    dst.sync_data()?;
    Ok(written)
}

fn read_full_or_eof(src: &mut File, buf: &mut [u8]) -> Result<usize, std::io::Error> {
    let mut filled = 0;
    while filled < buf.len() {
        let n = src.read(&mut buf[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::io::Seek;

    proptest! {
        #![proptest_config(ProptestConfig { cases: 64, ..ProptestConfig::default() })]

        #[test]
        fn prop_open_stream_hpke_rejects_random_bytes(
            body in proptest::collection::vec(any::<u8>(), 0..=512),
            magic in any::<bool>(),
        ) {
            let mut sealed = if magic { HPKE_MAGIC.to_vec() } else { Vec::new() };
            sealed.extend_from_slice(&body);
            let kp = HpkeKeypair::from_seed_ikm(&[0x42u8; 32]);
            prop_assert!(
                kp.open_stream_hpke(&mut sealed.as_slice(), &mut Vec::new(), u64::MAX).is_err()
            );
        }

        // Correct magic, sender key, lengths, and end marker, so only the tag can reject it.
        #[test]
        fn prop_open_stream_hpke_rejects_forged_chunk(
            chunk in proptest::collection::vec(any::<u8>(), 16..=512),
        ) {
            let kp = HpkeKeypair::from_seed_ikm(&[0x42u8; 32]);
            let mut sealed = HPKE_MAGIC.to_vec();
            sealed.extend_from_slice(&HpkeKeypair::generate().public_key_bytes());
            sealed.extend_from_slice(&(chunk.len() as u32).to_be_bytes());
            sealed.extend_from_slice(&chunk);
            sealed.extend_from_slice(&0u32.to_be_bytes());
            let mut out = Vec::new();
            prop_assert!(matches!(
                kp.open_stream_hpke(&mut sealed.as_slice(), &mut out, u64::MAX),
                Err(HpkeSealError::HpkeFailed)
            ));
            prop_assert!(out.is_empty());
        }
    }

    #[test]
    fn streaming_hpke_roundtrip() {
        let kp = HpkeKeypair::generate();
        let pk = kp.public_key_bytes();

        let dir = std::env::temp_dir().join(format!("macrodoc_hpke_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src_path = dir.join("in.bin");
        let dst_path = dir.join("out.hpke");

        let payload = vec![0x3Cu8; HPKE_CHUNK_LEN + 1024];
        std::fs::write(&src_path, &payload).unwrap();

        let mut src = File::open(&src_path).unwrap();
        let mut dst = File::options()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&dst_path)
            .unwrap();
        let n_sealed = seal_fd_hpke(&mut src, &pk, &mut dst).unwrap();
        assert!(n_sealed > payload.len() as u64);
        dst.rewind().unwrap();
        let sealed_bytes = std::fs::read(&dst_path).unwrap();
        assert_eq!(kp.open_stream(&sealed_bytes).unwrap(), payload);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn streaming_hpke_100mib_fd_bounded_ram() {
        let kp = HpkeKeypair::generate();
        let pk = kp.public_key_bytes();

        let dir = std::env::temp_dir().join(format!("macrodoc_hpke_100m_{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let src_path = dir.join("100mib.bin");
        let sealed_path = dir.join("import_01JTEST.hpke");
        let dec_path = dir.join("dec.bin");

        // Sparse 100 MiB file (instant zero-copy sparse backing on APFS/ext4/tmpfs)
        let target_len: u64 = 100 * 1024 * 1024;
        {
            let mut f = File::options()
                .create(true)
                .truncate(true)
                .write(true)
                .open(&src_path)
                .unwrap();
            f.set_len(target_len).unwrap();
            f.write_all(b"PDF-HEADER-1.7").unwrap();
            f.sync_data().unwrap();
        }

        let rss_before = current_rss_bytes();
        {
            let mut src = File::open(&src_path).unwrap();
            let mut dst = File::options()
                .create(true)
                .truncate(true)
                .write(true)
                .open(&sealed_path)
                .unwrap();
            let n_sealed = seal_fd_hpke(&mut src, &pk, &mut dst).unwrap();
            assert!(n_sealed > target_len);
        }
        let rss_after = current_rss_bytes();
        if let (Some(before), Some(after)) = (rss_before, rss_after) {
            let delta = after.saturating_sub(before);
            assert!(
                delta <= 24 * 1024 * 1024,
                "100 MiB HPKE seal RSS delta exceeded 24 MiB: {delta} B"
            );
        }

        // Verify streaming decode also restores exact 100 MiB without loading full stream in RAM.
        {
            let mut sealed = File::open(&sealed_path).unwrap();
            let mut dec = File::options()
                .create(true)
                .truncate(true)
                .write(true)
                .open(&dec_path)
                .unwrap();
            let n_dec = kp
                .open_stream_hpke(&mut sealed, &mut dec, u64::MAX)
                .unwrap();
            dec.sync_data().unwrap();
            assert_eq!(n_dec, target_len);
        }
        // Regression test: truncating at chunk boundary and appending `00000000` must be rejected!
        {
            let full = std::fs::read(&sealed_path).unwrap();
            // Header (40B) + chunk 0 len (4B) + chunk 0 ct (65536 + 16 B) + forged 00000000 EOF
            let mut truncated = full[..40 + 4 + HPKE_CHUNK_LEN + 16].to_vec();
            truncated.extend_from_slice(&0u32.to_be_bytes());
            assert!(matches!(
                kp.open_stream(&truncated),
                Err(HpkeSealError::InvalidFraming)
            ));
        }
        let mut head = [0u8; 14];
        let mut check = File::open(&dec_path).unwrap();
        check.read_exact(&mut head).unwrap();
        assert_eq!(&head, b"PDF-HEADER-1.7");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(target_os = "macos")]
    fn current_rss_bytes() -> Option<u64> {
        // Read self RSS via `ps -o rss=` only in test helper? Better: keep std-only or skip if unavailable.
        // Without unsafe FFI, return None on platforms without /proc/self/statm; test still validates 64 KiB streaming path.
        None
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn current_rss_bytes() -> Option<u64> {
        let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
        let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
        Some(pages * 4096)
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
    fn current_rss_bytes() -> Option<u64> {
        None
    }
}
