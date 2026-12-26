// SPDX-License-Identifier: MPL-2.0

//! `MDOCSTR2` 64 KiB chunked STREAM AEAD (`AES-256-GCM`).
//!
//! 32-byte header:
//! `magic (8B = b"MDOCSTR2") || alg_id (1B) || chunk_shift (1B = 16) || reserved (6B) || file_salt (16B)`
//!
//! Key & nonce derivation:
//! `(K_file [32B], nonce_prefix [7B]) = HKDF-SHA256(ikm = master_key, salt = file_salt, info = b"macrodoc.v2.stream" || expected_plaintext_sha256_32B)`.
//!
//! Chunk `i` uses 12-byte nonce `nonce_prefix_7B || i.to_be_bytes() (4B) || is_final_u8`,
//! authenticating `header_bytes (32B) || i.to_be_bytes() (4B) || is_final_u8` (37B) as AAD.

use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::FileExt;

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce as AwsNonce, UnboundKey};
use hkdf::Hkdf;
use rand::TryRng;
use rand::rngs::SysRng;
use sha2::{Digest, Sha256};
use thiserror::Error;
use zeroize::{Zeroize, Zeroizing};

use macrodoc_imaging::Sha256Digest;

pub const MDOCSTR2_MAGIC: &[u8; 8] = b"MDOCSTR2";
pub const MDOCSTR2_CHUNK_SHIFT: u8 = 16; // 65,536 bytes
pub const MDOCSTR2_CHUNK_PLAIN_LEN: usize = 65_536;
pub const MDOCSTR2_HEADER_LEN: usize = 32;
pub const MDOCSTR2_TAG_LEN: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum StreamAlgorithm {
    Aes256Gcm = 2,
}

impl TryFrom<u8> for StreamAlgorithm {
    type Error = StreamError;

    fn try_from(v: u8) -> Result<Self, Self::Error> {
        match v {
            2 => Ok(Self::Aes256Gcm),
            other => Err(StreamError::UnsupportedAlgorithm(other)),
        }
    }
}

#[derive(Debug, Error)]
pub enum StreamError {
    #[error("invalid MDOCSTR2 header")]
    InvalidHeader,
    #[error("unsupported cipher algorithm id: {0}")]
    UnsupportedAlgorithm(u8),
    #[error("unsupported chunk_shift: {0} (expected 16)")]
    UnsupportedChunkShift(u8),
    #[error("AEAD authentication failure at chunk {0}")]
    AuthFailed(u32),
    #[error("unexpected plaintext length or truncation")]
    UnexpectedEof,
    #[error("plaintext SHA-256 mismatch (expected {expected}, got {actual})")]
    PlaintextHashMismatch {
        expected: Sha256Digest,
        actual: Sha256Digest,
    },
    #[error("chunk index out of bounds: {0}")]
    ChunkOutOfBounds(u32),
    #[error("duplicate write to chunk index {0}")]
    DuplicateChunkIndex(u32),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("CSPRNG failure")]
    RngFailed,
    #[error("cipher key derivation or initialization failed")]
    CipherError,
}

/// Parsed 32-byte `MDOCSTR2` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MdocStreamHeader {
    pub alg: StreamAlgorithm,
    pub chunk_shift: u8,
    pub file_salt: [u8; 16],
}

impl MdocStreamHeader {
    /// Generates a fresh 32-byte header using the OS CSPRNG.
    pub fn generate(alg: StreamAlgorithm) -> Result<Self, StreamError> {
        let mut salt = [0u8; 16];
        SysRng
            .try_fill_bytes(&mut salt)
            .map_err(|_| StreamError::RngFailed)?;
        Ok(Self {
            alg,
            chunk_shift: MDOCSTR2_CHUNK_SHIFT,
            file_salt: salt,
        })
    }

    pub fn to_bytes(&self) -> [u8; MDOCSTR2_HEADER_LEN] {
        let mut hdr = [0u8; MDOCSTR2_HEADER_LEN];
        hdr[..8].copy_from_slice(MDOCSTR2_MAGIC);
        hdr[8] = self.alg as u8;
        hdr[9] = self.chunk_shift;
        hdr[16..32].copy_from_slice(&self.file_salt);
        hdr
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, StreamError> {
        if bytes.len() < MDOCSTR2_HEADER_LEN || &bytes[..8] != MDOCSTR2_MAGIC {
            return Err(StreamError::InvalidHeader);
        }
        let alg = StreamAlgorithm::try_from(bytes[8])?;
        if bytes[9] != MDOCSTR2_CHUNK_SHIFT {
            return Err(StreamError::UnsupportedChunkShift(bytes[9]));
        }
        if bytes[10..16] != [0u8; 6] {
            return Err(StreamError::InvalidHeader);
        }
        let mut file_salt = [0u8; 16];
        file_salt.copy_from_slice(&bytes[16..32]);
        Ok(Self {
            alg,
            chunk_shift: bytes[9],
            file_salt,
        })
    }
}

/// Keyed chunked AEAD cipher bound to a 32-byte master key, 16-byte salt, and plaintext SHA-256.
pub struct MdocStreamCipher {
    header: MdocStreamHeader,
    header_bytes: [u8; MDOCSTR2_HEADER_LEN],
    aead: LessSafeKey,
    nonce_prefix: Zeroizing<[u8; 7]>,
    expected_plaintext_sha256: Sha256Digest,
}

impl MdocStreamCipher {
    /// Derives `K_file` and `nonce_prefix_7B` via HKDF-SHA256 and pre-expands the cipher key once.
    pub fn new(
        master_key: &[u8; 32],
        header: MdocStreamHeader,
        expected_plaintext_sha256: Sha256Digest,
    ) -> Result<Self, StreamError> {
        let mut info = Vec::with_capacity(18 + 32);
        info.extend_from_slice(b"macrodoc.v2.stream");
        info.extend_from_slice(&expected_plaintext_sha256.0);

        let hk = Hkdf::<Sha256>::new(Some(&header.file_salt), master_key);
        let mut okm = Zeroizing::new([0u8; 39]);
        hk.expand(&info, okm.as_mut())
            .map_err(|_| StreamError::CipherError)?;

        let mut k_file = Zeroizing::new([0u8; 32]);
        k_file.copy_from_slice(&okm[..32]);
        let mut nonce_prefix = Zeroizing::new([0u8; 7]);
        nonce_prefix.copy_from_slice(&okm[32..39]);

        let algorithm = match header.alg {
            StreamAlgorithm::Aes256Gcm => &AES_256_GCM,
        };
        let aead = LessSafeKey::new(
            UnboundKey::new(algorithm, k_file.as_ref()).map_err(|_| StreamError::CipherError)?,
        );
        drop(k_file);

        let header_bytes = header.to_bytes();
        Ok(Self {
            header,
            header_bytes,
            aead,
            nonce_prefix,
            expected_plaintext_sha256,
        })
    }

    pub fn header(&self) -> MdocStreamHeader {
        self.header
    }

    pub fn header_bytes(&self) -> &[u8; MDOCSTR2_HEADER_LEN] {
        &self.header_bytes
    }

    pub fn expected_sha256(&self) -> Sha256Digest {
        self.expected_plaintext_sha256
    }

    fn chunk_aad(&self, chunk_index: u32, is_final: bool) -> [u8; MDOCSTR2_HEADER_LEN + 5] {
        let mut aad = [0u8; MDOCSTR2_HEADER_LEN + 5];
        aad[..MDOCSTR2_HEADER_LEN].copy_from_slice(&self.header_bytes);
        aad[MDOCSTR2_HEADER_LEN..MDOCSTR2_HEADER_LEN + 4]
            .copy_from_slice(&chunk_index.to_be_bytes());
        aad[MDOCSTR2_HEADER_LEN + 4] = u8::from(is_final);
        aad
    }

    /// Encrypts an entire buffer in 64 KiB STREAM chunks (`MDOCSTR2` header prepended).
    pub fn encrypt_all(&self, plaintext: &[u8]) -> Result<Vec<u8>, StreamError> {
        let chunk_count = plaintext.len().div_ceil(MDOCSTR2_CHUNK_PLAIN_LEN).max(1);
        let out = Vec::with_capacity(
            MDOCSTR2_HEADER_LEN + plaintext.len() + chunk_count * MDOCSTR2_TAG_LEN,
        );
        let mut writer = MdocStreamWriter::start(self, out)?;
        writer.write_all(plaintext)?;
        let (out, _, _) = writer.finish()?;
        Ok(out)
    }

    /// Decrypts a complete `MDOCSTR2` buffer, validating every chunk tag, final flag, and SHA-256.
    pub fn decrypt_all(&self, stream: &[u8]) -> Result<Vec<u8>, StreamError> {
        if stream.len() < MDOCSTR2_HEADER_LEN + MDOCSTR2_TAG_LEN {
            return Err(StreamError::UnexpectedEof);
        }
        let parsed = MdocStreamHeader::parse(&stream[..MDOCSTR2_HEADER_LEN])?;
        if parsed != self.header || stream[..MDOCSTR2_HEADER_LEN] != self.header_bytes {
            return Err(StreamError::InvalidHeader);
        }

        let payload = &stream[MDOCSTR2_HEADER_LEN..];
        let stride = MDOCSTR2_CHUNK_PLAIN_LEN + MDOCSTR2_TAG_LEN;
        let full_chunks = payload.len() / stride;
        let rem = payload.len() % stride;

        let chunk_count = if rem == 0 && !payload.is_empty() {
            full_chunks
        } else {
            full_chunks + 1
        };

        let mut plaintext =
            Vec::with_capacity(payload.len().saturating_sub(chunk_count * MDOCSTR2_TAG_LEN));
        let mut offset = 0usize;
        for idx in 0..chunk_count {
            let is_final = idx + 1 == chunk_count;
            let end = if is_final {
                payload.len()
            } else {
                offset + stride
            };
            let ct = &payload[offset..end];
            if ct.len() < MDOCSTR2_TAG_LEN {
                return Err(StreamError::UnexpectedEof);
            }
            let pt = Zeroizing::new(self.open_chunk(idx as u32, is_final, ct)?);
            plaintext.extend_from_slice(&pt);
            offset = end;
        }

        let actual_sha = Sha256Digest(Sha256::digest(&plaintext).into());
        if !actual_sha.ct_eq(&self.expected_plaintext_sha256) {
            return Err(StreamError::PlaintextHashMismatch {
                expected: self.expected_plaintext_sha256,
                actual: actual_sha,
            });
        }
        Ok(plaintext)
    }

    /// Encrypts a single chunk at index `chunk_index` with `is_final` flag.
    pub fn seal_chunk(
        &self,
        chunk_index: u32,
        is_final: bool,
        plaintext_chunk: &[u8],
    ) -> Result<Vec<u8>, StreamError> {
        let mut nonce12 = [0u8; 12];
        nonce12[..7].copy_from_slice(self.nonce_prefix.as_ref());
        nonce12[7..11].copy_from_slice(&chunk_index.to_be_bytes());
        nonce12[11] = u8::from(is_final);
        let aad = self.chunk_aad(chunk_index, is_final);

        let mut buf = Vec::with_capacity(plaintext_chunk.len() + MDOCSTR2_TAG_LEN);
        buf.extend_from_slice(plaintext_chunk);
        self.aead
            .seal_in_place_append_tag(
                AwsNonce::assume_unique_for_key(nonce12),
                Aad::from(&aad),
                &mut buf,
            )
            .map_err(|_| StreamError::AuthFailed(chunk_index))?;
        Ok(buf)
    }

    /// Decrypts a single ciphertext chunk (`plaintext || 16B tag`) at `chunk_index` in O(1) time.
    pub fn open_chunk(
        &self,
        chunk_index: u32,
        is_final: bool,
        ciphertext_chunk: &[u8],
    ) -> Result<Vec<u8>, StreamError> {
        if ciphertext_chunk.len() < MDOCSTR2_TAG_LEN {
            return Err(StreamError::UnexpectedEof);
        }
        let mut nonce12 = [0u8; 12];
        nonce12[..7].copy_from_slice(self.nonce_prefix.as_ref());
        nonce12[7..11].copy_from_slice(&chunk_index.to_be_bytes());
        nonce12[11] = u8::from(is_final);
        let aad = self.chunk_aad(chunk_index, is_final);

        let mut buf = ciphertext_chunk.to_vec();
        let pt_len = self
            .aead
            .open_in_place(
                AwsNonce::assume_unique_for_key(nonce12),
                Aad::from(&aad),
                &mut buf,
            )
            .map_err(|_| StreamError::AuthFailed(chunk_index))?
            .len();
        buf.truncate(pt_len);
        Ok(buf)
    }

    /// Computes exact byte offset `(file_offset, chunk_ct_len, is_final)` for O(1) random-access read.
    pub fn chunk_byte_range(
        total_plaintext_len: usize,
        chunk_index: u32,
    ) -> Result<(u64, usize, bool), StreamError> {
        let total_chunks = total_plaintext_len
            .div_ceil(MDOCSTR2_CHUNK_PLAIN_LEN)
            .max(1);
        let idx = chunk_index as usize;
        if idx >= total_chunks {
            return Err(StreamError::ChunkOutOfBounds(chunk_index));
        }
        let is_final = idx + 1 == total_chunks;
        let plain_len = if total_plaintext_len == 0 {
            0
        } else if is_final {
            let rem = total_plaintext_len % MDOCSTR2_CHUNK_PLAIN_LEN;
            if rem == 0 {
                MDOCSTR2_CHUNK_PLAIN_LEN
            } else {
                rem
            }
        } else {
            MDOCSTR2_CHUNK_PLAIN_LEN
        };
        let stride = (MDOCSTR2_CHUNK_PLAIN_LEN + MDOCSTR2_TAG_LEN) as u64;
        let offset = (MDOCSTR2_HEADER_LEN as u64) + (idx as u64) * stride;
        Ok((offset, plain_len + MDOCSTR2_TAG_LEN, is_final))
    }

    pub fn expected_cipher_len(total_plaintext_len: usize) -> u64 {
        let total_chunks = total_plaintext_len
            .div_ceil(MDOCSTR2_CHUNK_PLAIN_LEN)
            .max(1);
        MDOCSTR2_HEADER_LEN as u64
            + total_plaintext_len as u64
            + (total_chunks * MDOCSTR2_TAG_LEN) as u64
    }
}

/// Unified write-once 64 KiB `MDOCSTR2` streaming writer shared by CAS, Outbox, and Backups.
pub struct MdocStreamWriter<'a, W: Write> {
    cipher: &'a MdocStreamCipher,
    dst: Option<W>,
    buf: Vec<u8>,
    sha: Sha256,
    chunk_idx: u32,
    plaintext_bytes: u64,
    cipher_bytes: u64,
    finished: bool,
}

impl<'a, W: Write> MdocStreamWriter<'a, W> {
    /// Emits the 32-byte `MDOCSTR2` header and prepares sequential monotonic chunk writes.
    pub fn start(cipher: &'a MdocStreamCipher, mut dst: W) -> Result<Self, StreamError> {
        dst.write_all(cipher.header_bytes())?;
        Ok(Self {
            cipher,
            dst: Some(dst),
            buf: Vec::with_capacity(MDOCSTR2_CHUNK_PLAIN_LEN * 2),
            sha: Sha256::new(),
            chunk_idx: 0,
            plaintext_bytes: 0,
            cipher_bytes: MDOCSTR2_HEADER_LEN as u64,
            finished: false,
        })
    }

    /// Seals the final chunk. Fails before writing it when the plaintext does not match the SHA-256
    /// in the key derivation, because no reader could open that stream.
    pub fn finish(mut self) -> Result<(W, u64, u64), StreamError> {
        if self.finished {
            return Err(StreamError::DuplicateChunkIndex(self.chunk_idx));
        }
        let actual = Sha256Digest(self.sha.finalize_reset().into());
        let expected = self.cipher.expected_sha256();
        if !actual.ct_eq(&expected) {
            return Err(StreamError::PlaintextHashMismatch { expected, actual });
        }
        let mut dst = self.dst.take().ok_or(StreamError::UnexpectedEof)?;
        while self.buf.len() > MDOCSTR2_CHUNK_PLAIN_LEN {
            let ct = self.cipher.seal_chunk(
                self.chunk_idx,
                false,
                &self.buf[..MDOCSTR2_CHUNK_PLAIN_LEN],
            )?;
            dst.write_all(&ct)?;
            self.cipher_bytes += ct.len() as u64;
            self.buf.drain(..MDOCSTR2_CHUNK_PLAIN_LEN);
            self.chunk_idx += 1;
        }
        let ct = self.cipher.seal_chunk(self.chunk_idx, true, &self.buf)?;
        dst.write_all(&ct)?;
        self.cipher_bytes += ct.len() as u64;
        self.buf.zeroize();
        self.buf.clear();
        self.finished = true;
        Ok((dst, self.plaintext_bytes, self.cipher_bytes))
    }
}

impl<W: Write> Drop for MdocStreamWriter<'_, W> {
    fn drop(&mut self) {
        self.buf.zeroize();
    }
}

impl<W: Write> Write for MdocStreamWriter<'_, W> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if self.finished {
            return Err(std::io::Error::other(StreamError::DuplicateChunkIndex(
                self.chunk_idx,
            )));
        }
        self.buf.extend_from_slice(data);
        self.sha.update(data);
        self.plaintext_bytes += data.len() as u64;
        let dst = self
            .dst
            .as_mut()
            .ok_or_else(|| std::io::Error::other("MDOCSTR2 writer already finished"))?;
        while self.buf.len() > MDOCSTR2_CHUNK_PLAIN_LEN {
            let ct = self
                .cipher
                .seal_chunk(self.chunk_idx, false, &self.buf[..MDOCSTR2_CHUNK_PLAIN_LEN])
                .map_err(std::io::Error::other)?;
            dst.write_all(&ct)?;
            self.cipher_bytes += ct.len() as u64;
            self.buf.drain(..MDOCSTR2_CHUNK_PLAIN_LEN);
            self.chunk_idx += 1;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if let Some(dst) = self.dst.as_mut() {
            dst.flush()?;
        }
        Ok(())
    }
}

/// Constant-RAM streaming 64 KiB `MDOCSTR2` reader authenticating every chunk and verifying
/// the full plaintext SHA-256 on EOF.
pub struct MdocStreamReader<'a, R: Read> {
    cipher: &'a MdocStreamCipher,
    src: R,
    ct_buf: Vec<u8>,
    pt_buf: Vec<u8>,
    pt_pos: usize,
    chunk_idx: u32,
    sha: Sha256,
    src_eof: bool,
    verified_eof: bool,
}

impl<'a, R: Read> MdocStreamReader<'a, R> {
    /// Opens a streaming reader positioned right after a verified `MDOCSTR2` header.
    /// Set `header_already_consumed` to `true` if the caller already read and parsed the 32-byte header.
    pub fn open(
        cipher: &'a MdocStreamCipher,
        mut src: R,
        header_already_consumed: bool,
    ) -> Result<Self, StreamError> {
        if !header_already_consumed {
            let mut hdr = [0u8; MDOCSTR2_HEADER_LEN];
            src.read_exact(&mut hdr)
                .map_err(|_| StreamError::UnexpectedEof)?;
            if hdr != *cipher.header_bytes() {
                return Err(StreamError::InvalidHeader);
            }
        }
        Ok(Self {
            cipher,
            src,
            ct_buf: Vec::with_capacity(MDOCSTR2_CHUNK_PLAIN_LEN + MDOCSTR2_TAG_LEN + 1),
            pt_buf: Vec::new(),
            pt_pos: 0,
            chunk_idx: 0,
            sha: Sha256::new(),
            src_eof: false,
            verified_eof: false,
        })
    }

    fn refill(&mut self) -> std::io::Result<()> {
        const STRIDE: usize = MDOCSTR2_CHUNK_PLAIN_LEN + MDOCSTR2_TAG_LEN;
        self.pt_buf.zeroize();
        self.pt_buf.clear();
        self.pt_pos = 0;

        if self.verified_eof {
            return Ok(());
        }

        // Fill up to STRIDE + 1 bytes so we know whether the current chunk is final without Seek.
        while !self.src_eof && self.ct_buf.len() < STRIDE + 1 {
            let need = (STRIDE + 1) - self.ct_buf.len();
            let old_len = self.ct_buf.len();
            self.ct_buf.resize(old_len + need, 0);
            let n = self.src.read(&mut self.ct_buf[old_len..])?;
            self.ct_buf.truncate(old_len + n);
            if n == 0 {
                self.src_eof = true;
            }
        }

        if self.ct_buf.len() > STRIDE {
            let pt = self
                .cipher
                .open_chunk(self.chunk_idx, false, &self.ct_buf[..STRIDE])
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            self.sha.update(&pt);
            self.pt_buf = pt;
            self.ct_buf.drain(..STRIDE);
            self.chunk_idx += 1;
            Ok(())
        } else {
            if self.ct_buf.len() < MDOCSTR2_TAG_LEN {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    StreamError::UnexpectedEof,
                ));
            }
            let pt = self
                .cipher
                .open_chunk(self.chunk_idx, true, &self.ct_buf)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            self.ct_buf.clear();
            self.sha.update(&pt);
            let actual_sha = Sha256Digest(self.sha.clone().finalize().into());
            if !actual_sha.ct_eq(&self.cipher.expected_sha256()) {
                let mut wiped = pt;
                wiped.zeroize();
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    StreamError::PlaintextHashMismatch {
                        expected: self.cipher.expected_sha256(),
                        actual: actual_sha,
                    },
                ));
            }
            self.pt_buf = pt;
            self.verified_eof = true;
            Ok(())
        }
    }
}

impl<R: Read> Drop for MdocStreamReader<'_, R> {
    fn drop(&mut self) {
        self.pt_buf.zeroize();
    }
}

impl<R: Read> Read for MdocStreamReader<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        while self.pt_pos >= self.pt_buf.len() {
            if self.verified_eof {
                return Ok(0);
            }
            self.refill()?;
        }
        let avail = &self.pt_buf[self.pt_pos..];
        let n = avail.len().min(out.len());
        out[..n].copy_from_slice(&avail[..n]);
        self.pt_pos += n;
        Ok(n)
    }
}

/// O(1) random-access `MDOCSTR2` file reader that authenticates the final chunk against the
/// expected CAS SHA-256 on `open` before allowing random chunk reads.
pub struct MdocStreamRandomReader {
    file: File,
    cipher: MdocStreamCipher,
    plaintext_len: usize,
    chunk_count: usize,
}

impl MdocStreamRandomReader {
    /// Opens an `MDOCSTR2` file, checks exact disk size, and authenticates the final chunk tag
    /// via one `pread` bound to `master_key` and `expected_sha256` before serving O(1) reads.
    pub fn open(
        file: File,
        master_key: &[u8; 32],
        expected_sha256: Sha256Digest,
        plaintext_len: usize,
    ) -> Result<Self, StreamError> {
        let mut hdr_bytes = [0u8; MDOCSTR2_HEADER_LEN];
        file.read_exact_at(&mut hdr_bytes, 0)?;
        let header = MdocStreamHeader::parse(&hdr_bytes)?;
        let expected_disk_len = MdocStreamCipher::expected_cipher_len(plaintext_len);
        let actual_disk_len = file.metadata()?.len();
        if actual_disk_len != expected_disk_len {
            return Err(StreamError::UnexpectedEof);
        }
        let chunk_count = plaintext_len.div_ceil(MDOCSTR2_CHUNK_PLAIN_LEN).max(1);
        let cipher = MdocStreamCipher::new(master_key, header, expected_sha256)?;

        let final_idx = (chunk_count - 1) as u32;
        let (final_off, final_ct_len, is_final) =
            MdocStreamCipher::chunk_byte_range(plaintext_len, final_idx)?;
        let mut final_ct = vec![0u8; final_ct_len];
        file.read_exact_at(&mut final_ct, final_off)?;
        let _ = Zeroizing::new(cipher.open_chunk(final_idx, is_final, &final_ct)?);

        Ok(Self {
            file,
            cipher,
            plaintext_len,
            chunk_count,
        })
    }

    pub fn chunk_count(&self) -> usize {
        self.chunk_count
    }

    pub fn read_chunk_o1(&self, chunk_index: u32) -> Result<Vec<u8>, StreamError> {
        let (offset, ct_len, is_final) =
            MdocStreamCipher::chunk_byte_range(self.plaintext_len, chunk_index)?;
        let mut ct = vec![0u8; ct_len];
        self.file.read_exact_at(&mut ct, offset)?;
        self.cipher.open_chunk(chunk_index, is_final, &ct)
    }

    pub fn decrypt_all_verified(&self) -> Result<Vec<u8>, StreamError> {
        let mut out = Vec::with_capacity(self.plaintext_len);
        let mut hasher = Sha256::new();
        for idx in 0..self.chunk_count {
            let pt = Zeroizing::new(self.read_chunk_o1(idx as u32)?);
            hasher.update(pt.as_slice());
            out.extend_from_slice(&pt);
        }
        let actual = Sha256Digest(hasher.finalize().into());
        if !actual.ct_eq(&self.cipher.expected_sha256()) {
            return Err(StreamError::PlaintextHashMismatch {
                expected: self.cipher.expected_sha256(),
                actual,
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn test_digest(data: &[u8]) -> Sha256Digest {
        Sha256Digest(Sha256::digest(data).into())
    }

    #[test]
    fn header_rejects_unsupported_algorithm_id() {
        let mut bytes = MdocStreamHeader::generate(StreamAlgorithm::Aes256Gcm)
            .unwrap()
            .to_bytes();
        assert_eq!(bytes[8], 2);
        bytes[8] = 1;
        assert!(matches!(
            MdocStreamHeader::parse(&bytes),
            Err(StreamError::UnsupportedAlgorithm(1))
        ));
    }

    // Two other implementations, one in CryptoKit and one in Python, give the same values (#75). A
    // mismatch means that this build changed the format and cannot read older files.
    #[test]
    fn format_matches_fixed_vectors() {
        const VECTORS: [(usize, usize, &str); 5] = [
            (
                0,
                48,
                "4ab4f4b2a3902396ea5c0dc4120414256716c105e10161d0687b222274d6b753",
            ),
            (
                1,
                49,
                "c483964df632b3128b6a7f7552f83409823f38f3296fdc7ba634fbbd2498b47d",
            ),
            (
                65_536,
                65_584,
                "b7209edc267dd91506e10366afe9802b1ccbc654c7b237d1f1e125008d3afdce",
            ),
            (
                65_537,
                65_601,
                "7a058c7d2531d213327d2985b910a46481ca585bc22f5bc3bf63696a4d56bb03",
            ),
            (
                196_613,
                196_709,
                "9491be324c2e4d802d87899e72dde124d5e65ecf2aa1069d2ed2125d9e861924",
            ),
        ];
        let master: [u8; 32] = std::array::from_fn(|i| i as u8);
        let header = MdocStreamHeader {
            alg: StreamAlgorithm::Aes256Gcm,
            chunk_shift: MDOCSTR2_CHUNK_SHIFT,
            file_salt: std::array::from_fn(|i| 32 + i as u8),
        };

        for (plain_len, file_len, file_sha256) in VECTORS {
            let plaintext: Vec<u8> = (0..plain_len).map(|i| (i % 251) as u8).collect();
            let cipher = MdocStreamCipher::new(&master, header, test_digest(&plaintext)).unwrap();
            let file = cipher.encrypt_all(&plaintext).unwrap();
            assert_eq!(file.len(), file_len);
            assert_eq!(
                test_digest(&file).to_hex(),
                file_sha256,
                "{plain_len} bytes"
            );
            assert_eq!(cipher.decrypt_all(&file).unwrap(), plaintext);
        }
    }

    #[test]
    fn o1_seek_and_tamper_rejection() {
        let master = [0x42u8; 32];
        let pt = vec![0x5Au8; MDOCSTR2_CHUNK_PLAIN_LEN * 2 + 321];
        let sha = test_digest(&pt);

        let hdr = MdocStreamHeader::generate(StreamAlgorithm::Aes256Gcm).unwrap();
        let cipher = MdocStreamCipher::new(&master, hdr, sha).unwrap();
        let ct = cipher.encrypt_all(&pt).unwrap();

        assert_eq!(cipher.decrypt_all(&ct).unwrap(), pt);

        let (off1, len1, fin1) = MdocStreamCipher::chunk_byte_range(pt.len(), 1).unwrap();
        assert!(!fin1);
        let c1 = cipher
            .open_chunk(1, fin1, &ct[off1 as usize..off1 as usize + len1])
            .unwrap();
        assert_eq!(
            c1,
            &pt[MDOCSTR2_CHUNK_PLAIN_LEN..MDOCSTR2_CHUNK_PLAIN_LEN * 2]
        );

        let (off2, len2, fin2) = MdocStreamCipher::chunk_byte_range(pt.len(), 2).unwrap();
        assert!(fin2);
        let c2 = cipher
            .open_chunk(2, fin2, &ct[off2 as usize..off2 as usize + len2])
            .unwrap();
        assert_eq!(c2, &pt[MDOCSTR2_CHUNK_PLAIN_LEN * 2..]);

        let mut tampered = ct.clone();
        tampered[MDOCSTR2_HEADER_LEN + 100] ^= 0x01;
        assert!(matches!(
            cipher.decrypt_all(&tampered),
            Err(StreamError::AuthFailed(0))
        ));

        let truncated = &ct[..MDOCSTR2_HEADER_LEN + MDOCSTR2_CHUNK_PLAIN_LEN + MDOCSTR2_TAG_LEN];
        assert!(matches!(
            cipher.decrypt_all(truncated),
            Err(StreamError::AuthFailed(0))
        ));

        let pt3: Vec<u8> = (0..(MDOCSTR2_CHUNK_PLAIN_LEN * 3))
            .map(|i| (i % 251) as u8)
            .collect();
        let sha3 = test_digest(&pt3);
        let cipher3 = MdocStreamCipher::new(
            &master,
            MdocStreamHeader::generate(StreamAlgorithm::Aes256Gcm).unwrap(),
            sha3,
        )
        .unwrap();
        let ct = cipher3.encrypt_all(&pt3).unwrap();
        let stride = MDOCSTR2_CHUNK_PLAIN_LEN + MDOCSTR2_TAG_LEN;
        let mut swapped = ct.clone();
        let (c0, rest) = swapped[MDOCSTR2_HEADER_LEN..].split_at_mut(stride);
        c0.swap_with_slice(&mut rest[..stride]);
        assert!(cipher3.decrypt_all(&swapped).is_err());

        let mut deleted = Vec::with_capacity(ct.len() - stride);
        deleted.extend_from_slice(&ct[..MDOCSTR2_HEADER_LEN + stride]);
        deleted.extend_from_slice(&ct[MDOCSTR2_HEADER_LEN + stride * 2..]);
        assert!(cipher3.decrypt_all(&deleted).is_err());
    }

    #[test]
    fn writer_rejects_plaintext_that_differs_from_its_hash() {
        let promised = vec![0x5Au8; MDOCSTR2_CHUNK_PLAIN_LEN + 1];
        let mut received = promised.clone();
        received[0] ^= 0x01;

        let header = MdocStreamHeader::generate(StreamAlgorithm::Aes256Gcm).unwrap();
        let cipher = MdocStreamCipher::new(&[0x42u8; 32], header, test_digest(&promised)).unwrap();
        let mut writer = MdocStreamWriter::start(&cipher, Vec::new()).unwrap();
        writer.write_all(&received).unwrap();

        assert!(matches!(
            writer.finish(),
            Err(StreamError::PlaintextHashMismatch { expected, actual })
                if expected == test_digest(&promised) && actual == test_digest(&received)
        ));
    }

    #[test]
    fn random_reader_authenticates_final_chunk_on_open() {
        let tmp = std::env::temp_dir().join(format!("macrodoc_str2_rr_{}", std::process::id()));
        std::fs::remove_dir_all(&tmp).ok();
        std::fs::create_dir_all(&tmp).unwrap();
        let path = tmp.join("blob.mdocstr2");

        let pt: Vec<u8> = (0..(MDOCSTR2_CHUNK_PLAIN_LEN * 2 + 123))
            .map(|i| (i % 199) as u8)
            .collect();
        let sha = test_digest(&pt);
        let key = [0x61u8; 32];
        let cipher = MdocStreamCipher::new(
            &key,
            MdocStreamHeader::generate(StreamAlgorithm::Aes256Gcm).unwrap(),
            sha,
        )
        .unwrap();
        {
            let f = std::fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .open(&path)
                .unwrap();
            let mut w = MdocStreamWriter::start(&cipher, f).unwrap();
            w.write_all(&pt[..50_000]).unwrap();
            w.write_all(&pt[50_000..]).unwrap();
            let (f_out, pt_len, _) = w.finish().unwrap();
            assert_eq!(pt_len as usize, pt.len());
            f_out.sync_data().unwrap();
        }

        // O(1) open authenticates final chunk + reads chunk 1 directly
        let rr =
            MdocStreamRandomReader::open(File::open(&path).unwrap(), &key, sha, pt.len()).unwrap();
        assert_eq!(rr.chunk_count(), 3);
        let c1 = rr.read_chunk_o1(1).unwrap();
        assert_eq!(
            c1,
            &pt[MDOCSTR2_CHUNK_PLAIN_LEN..MDOCSTR2_CHUNK_PLAIN_LEN * 2]
        );
        assert_eq!(rr.decrypt_all_verified().unwrap(), pt);

        // Wrong CAS SHA-256 fails immediately on open!
        let bad_sha = Sha256Digest([0xFFu8; 32]);
        assert!(matches!(
            MdocStreamRandomReader::open(File::open(&path).unwrap(), &key, bad_sha, pt.len()),
            Err(StreamError::AuthFailed(2))
        ));

        // Corrupting the final chunk byte fails on open before any O(1) read
        let mut disk = std::fs::read(&path).unwrap();
        let last = disk.len() - 1;
        disk[last] ^= 0x80;
        std::fs::write(&path, &disk).unwrap();
        assert!(matches!(
            MdocStreamRandomReader::open(File::open(&path).unwrap(), &key, sha, pt.len()),
            Err(StreamError::AuthFailed(2))
        ));

        std::fs::remove_dir_all(&tmp).ok();
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 64, ..ProptestConfig::default() })]

        #[test]
        fn prop_mdocstr2_roundtrip_and_tamper_rejected(
            data in proptest::collection::vec(any::<u8>(), 0..=(MDOCSTR2_CHUNK_PLAIN_LEN * 2 + 512)),
            flip_idx_seed in any::<usize>(),
        ) {
            let master = [0x33u8; 32];
            let sha = test_digest(&data);
            let header = MdocStreamHeader::generate(StreamAlgorithm::Aes256Gcm).unwrap();
            let cipher = MdocStreamCipher::new(&master, header, sha).unwrap();
            let ct = cipher.encrypt_all(&data).unwrap();
            prop_assert_eq!(cipher.decrypt_all(&ct).unwrap(), data);

            let flip_pos = MDOCSTR2_HEADER_LEN + (flip_idx_seed % (ct.len() - MDOCSTR2_HEADER_LEN));
            let mut tampered = ct.clone();
            tampered[flip_pos] ^= 0x80;
            prop_assert!(cipher.decrypt_all(&tampered).is_err());
        }

        #[test]
        fn prop_header_parse_accepts_only_what_it_writes(
            mut bytes in proptest::collection::vec(any::<u8>(), 0..=MDOCSTR2_HEADER_LEN * 2),
            // Most cases get a valid prefix, or the parser would reject nearly all of them.
            valid_prefix_len in prop_oneof![3 => Just(16usize), 1 => 0..16usize],
        ) {
            let valid = MdocStreamHeader::generate(StreamAlgorithm::Aes256Gcm).unwrap().to_bytes();
            let n = valid_prefix_len.min(bytes.len());
            bytes[..n].copy_from_slice(&valid[..n]);
            if let Ok(header) = MdocStreamHeader::parse(&bytes) {
                prop_assert_eq!(&header.to_bytes()[..], &bytes[..MDOCSTR2_HEADER_LEN]);
            }
        }

        #[test]
        fn prop_stream_reader_rejects_random_body(
            body in proptest::collection::vec(any::<u8>(), 0..=(MDOCSTR2_CHUNK_PLAIN_LEN + 512)),
        ) {
            let header = MdocStreamHeader::generate(StreamAlgorithm::Aes256Gcm).unwrap();
            let cipher =
                MdocStreamCipher::new(&[0x33u8; 32], header, test_digest(&body)).unwrap();
            let mut reader = MdocStreamReader::open(&cipher, body.as_slice(), true).unwrap();
            prop_assert!(reader.read_to_end(&mut Vec::new()).is_err());
        }
    }
}
