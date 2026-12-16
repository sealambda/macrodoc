// SPDX-License-Identifier: MPL-2.0

//! Constant-`128 KiB`-RAM `Z_NO_COMPRESSION` `Packfile v2` streamer (`0x78 0x01` + 5-byte stored
//! blocks + `zlib-rs` `Adler-32` + `SHA-1`/`SHA-256` trailer) and `128 KiB` `OBJ_BLOB`-discarding
//! inbound pack reader with intra-pack `OFS_DELTA`/`REF_DELTA` tree/commit resolution and
//! `16 MiB` circuit breaker (`Packfile v2` constant-RAM streaming).

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};

use flate2::{Decompress, FlushDecompress, Status as FlateStatus};
use gix_hash::{Kind as HashKind, ObjectId};
use serde::{Deserialize, Serialize};
use zlib_rs::adler32::adler32;
use zlib_rs::{DeflateConfig, compress_slice};

use super::GitSyncError;

/// Default `16 MiB` unexpected-pack-size circuit breaker for `allowFilter = false`.
pub const DEFAULT_PACK_CIRCUIT_BREAKER_BYTES: usize = 16 * 1024 * 1024;
/// Maximum RFC 1951 stored-block payload length (`65,535` bytes < `64 KiB`).
const STORED_BLOCK_MAX: usize = 65_535;
/// Maximum config blob (`.gitattributes` / `.lfsconfig`) buffered in RAM (`256 KiB`).
const MAX_CONFIG_BLOB_BYTES: usize = 256 * 1024;
/// Maximum structural (`COMMIT`/`TREE`/delta) object size (`16 MiB`).
const MAX_STRUCTURAL_OBJECT_BYTES: usize = DEFAULT_PACK_CIRCUIT_BREAKER_BYTES;
/// Hard ceiling on discarded inbound blob decompression (`256 MiB`) to prevent zlib CPU DoS.
const MAX_DISCARDED_BLOB_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum GitPackObjType {
    Commit = 1,
    Tree = 2,
    Blob = 3,
    Tag = 4,
    OfsDelta = 6,
    RefDelta = 7,
}

impl GitPackObjType {
    fn from_u8(v: u8) -> Result<Self, GitSyncError> {
        match v {
            1 => Ok(Self::Commit),
            2 => Ok(Self::Tree),
            3 => Ok(Self::Blob),
            4 => Ok(Self::Tag),
            6 => Ok(Self::OfsDelta),
            7 => Ok(Self::RefDelta),
            other => Err(GitSyncError::InvalidPack(format!(
                "unknown git pack object type {other}"
            ))),
        }
    }
}

/// Outbound object streamed into [`PackStreamWriter`].
pub enum PackOutboundObject<'a> {
    /// Small commit, tree, `.gitattributes`, or LFS pointer compressed with `zlib-rs`.
    Small {
        kind: GitPackObjType,
        data: &'a [u8],
    },
    /// Streaming `OBJ_BLOB` emitted in `<= 65,535 B` `Z_NO_COMPRESSION` stored blocks (`128 KiB` RAM).
    StreamingBlob {
        size: u64,
        reader: Box<dyn Read + Send + 'a>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackWriteSummary {
    pub object_count: u32,
    pub bytes_written: u64,
    pub trailer_oid_hex: String,
}

/// Constant-`128 KiB`-RAM `Packfile v2` writer.
pub struct PackStreamWriter<W: Write> {
    inner: W,
    hasher: gix_hash::Hasher,
    bytes_written: u64,
    remaining_objects: u32,
    total_objects: u32,
    scratch_buf: Vec<u8>,
}

impl<W: Write> PackStreamWriter<W> {
    pub fn new(mut writer: W, hash_kind: HashKind, num_objects: u32) -> Result<Self, GitSyncError> {
        let mut hdr = [0u8; 12];
        hdr[..4].copy_from_slice(b"PACK");
        hdr[4..8].copy_from_slice(&2u32.to_be_bytes());
        hdr[8..12].copy_from_slice(&num_objects.to_be_bytes());
        writer.write_all(&hdr)?;
        let mut hasher = gix_hash::hasher(hash_kind);
        hasher.update(&hdr);
        Ok(Self {
            inner: writer,
            hasher,
            bytes_written: 12,
            remaining_objects: num_objects,
            total_objects: num_objects,
            scratch_buf: vec![0u8; STORED_BLOCK_MAX],
        })
    }

    fn write_hashed(&mut self, bytes: &[u8]) -> Result<(), GitSyncError> {
        self.inner.write_all(bytes)?;
        self.hasher.update(bytes);
        self.bytes_written += bytes.len() as u64;
        Ok(())
    }

    pub fn write_small_object(
        &mut self,
        kind: GitPackObjType,
        data: &[u8],
    ) -> Result<(), GitSyncError> {
        if self.remaining_objects == 0 {
            return Err(GitSyncError::InvalidPack(
                "exceeded declared object count".into(),
            ));
        }
        self.remaining_objects -= 1;

        let header = encode_pack_obj_header(kind as u8, data.len() as u64);
        self.write_hashed(&header)?;

        let bound = zlib_rs::compress_bound(data.len());
        let mut out = vec![0u8; bound.max(64)];
        let (compressed, rc) = compress_slice(&mut out, data, DeflateConfig::default());
        if rc != zlib_rs::ReturnCode::Ok {
            return Err(GitSyncError::InvalidPack(format!(
                "zlib-rs deflate failed: {rc:?}"
            )));
        }
        self.write_hashed(compressed)?;
        Ok(())
    }

    /// Streams an `OBJ_BLOB` in `<= 65,535`-byte `Z_NO_COMPRESSION` stored blocks (`0x78, 0x01`)
    /// with zero LZ77 cycles and `128 KiB` constant RAM.
    pub fn write_streaming_blob_stored(
        &mut self,
        uncompressed_size: u64,
        reader: &mut dyn Read,
    ) -> Result<(), GitSyncError> {
        if self.remaining_objects == 0 {
            return Err(GitSyncError::InvalidPack(
                "exceeded declared object count".into(),
            ));
        }
        self.remaining_objects -= 1;

        let obj_hdr = encode_pack_obj_header(GitPackObjType::Blob as u8, uncompressed_size);
        self.write_hashed(&obj_hdr)?;

        // RFC 1950 zlib stored header (`CM=8, CINFO=7, FCHECK=1`).
        self.write_hashed(&[0x78, 0x01])?;

        let mut adler: u32 = 1;
        if uncompressed_size == 0 {
            // Empty 0 B blob requires a single final 5-byte stored block.
            self.write_hashed(&[0x01, 0x00, 0x00, 0xFF, 0xFF])?;
        } else {
            let mut remaining = uncompressed_size;
            while remaining > 0 {
                let want = (remaining as usize).min(STORED_BLOCK_MAX);
                reader
                    .read_exact(&mut self.scratch_buf[..want])
                    .map_err(map_blob_read_err)?;
                let filled = want;
                remaining -= filled as u64;
                let is_final = remaining == 0;
                let len_u16 = filled as u16;
                let nlen_u16 = !len_u16;
                let mut blk_hdr = [0u8; 5];
                blk_hdr[0] = u8::from(is_final);
                blk_hdr[1..3].copy_from_slice(&len_u16.to_le_bytes());
                blk_hdr[3..5].copy_from_slice(&nlen_u16.to_le_bytes());
                self.write_hashed(&blk_hdr)?;

                let chunk = &self.scratch_buf[..filled];
                self.inner.write_all(chunk)?;
                self.hasher.update(chunk);
                self.bytes_written += filled as u64;
                adler = adler32(adler, chunk);
            }
        }

        self.write_hashed(&adler.to_be_bytes())?;
        Ok(())
    }

    pub fn finish(mut self) -> Result<(W, PackWriteSummary), GitSyncError> {
        if self.remaining_objects != 0 {
            return Err(GitSyncError::InvalidPack(format!(
                "{} pack objects remaining before finish()",
                self.remaining_objects
            )));
        }
        let oid = self
            .hasher
            .try_finalize()
            .map_err(|e| GitSyncError::InvalidPack(e.to_string()))?;
        self.inner.write_all(oid.as_bytes())?;
        self.inner.flush()?;
        let bytes_written = self.bytes_written + oid.as_bytes().len() as u64;
        Ok((
            self.inner,
            PackWriteSummary {
                object_count: self.total_objects,
                bytes_written,
                trailer_oid_hex: oid.to_hex().to_string(),
            },
        ))
    }
}

fn map_blob_read_err(e: std::io::Error) -> GitSyncError {
    if e.kind() == std::io::ErrorKind::UnexpectedEof {
        GitSyncError::InvalidPack("streaming blob ended before declared size".into())
    } else {
        GitSyncError::Io(e)
    }
}

pub fn encode_pack_obj_header(obj_type: u8, mut size: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(10);
    let mut byte = ((obj_type & 0x07) << 4) | ((size & 0x0F) as u8);
    size >>= 4;
    if size > 0 {
        byte |= 0x80;
    }
    out.push(byte);
    while size > 0 {
        let mut next = (size & 0x7F) as u8;
        size >>= 7;
        if size > 0 {
            next |= 0x80;
        }
        out.push(next);
    }
    out
}

/// Decoded metadata objects retained from an inbound pack (`COMMIT`, `TREE`, and targeted config `BLOB`s).
/// All other `OBJ_BLOB` objects are discarded on the fly in `<= 64 KiB` chunks!
#[derive(Debug, Default)]
pub struct ParsedPackMetadata {
    pub commits: HashMap<ObjectId, Vec<u8>>,
    pub trees: HashMap<ObjectId, Vec<u8>>,
    pub config_blobs: HashMap<ObjectId, Vec<u8>>,
    pub discarded_blob_count: usize,
    pub discarded_blob_bytes: u64,
    pub pack_bytes_read: usize,
}

/// Streams an inbound Git `Packfile v2`, discarding non-config `OBJ_BLOB` payloads in `<= 64 KiB`
/// chunks, resolving intra-pack `OFS_DELTA` and `REF_DELTA` `COMMIT`/`TREE` entries, and tripping
/// the `16 MiB` circuit breaker cleanly before OOM.
pub fn parse_inbound_pack_discarding_blobs(
    pack_bytes: &[u8],
    hash_kind: HashKind,
    wanted_config_blobs: &HashSet<ObjectId>,
    circuit_breaker_bytes: usize,
) -> Result<ParsedPackMetadata, GitSyncError> {
    if pack_bytes.len() > circuit_breaker_bytes {
        return Err(GitSyncError::PackCircuitBreakerTripped {
            bytes: pack_bytes.len(),
            limit: circuit_breaker_bytes,
        });
    }
    let hash_len = hash_kind.len_in_bytes();
    if pack_bytes.len() < 12 + hash_len || &pack_bytes[..4] != b"PACK" {
        return Err(GitSyncError::InvalidPack("missing PACK header".into()));
    }
    let ver_bytes: [u8; 4] = pack_bytes[4..8]
        .try_into()
        .map_err(|_| GitSyncError::InvalidPack("truncated pack version".into()))?;
    let version = u32::from_be_bytes(ver_bytes);
    if version != 2 {
        return Err(GitSyncError::InvalidPack(format!(
            "unsupported pack version {version}"
        )));
    }
    let count_bytes: [u8; 4] = pack_bytes[8..12]
        .try_into()
        .map_err(|_| GitSyncError::InvalidPack("truncated object count".into()))?;
    let obj_count = u32::from_be_bytes(count_bytes);
    let data_end = pack_bytes.len() - hash_len;

    // Verify pack trailer checksum
    let mut trailer_hasher = gix_hash::hasher(hash_kind);
    trailer_hasher.update(&pack_bytes[..data_end]);
    let computed_trailer = trailer_hasher
        .try_finalize()
        .map_err(|e| GitSyncError::InvalidPack(e.to_string()))?;
    if computed_trailer.as_bytes() != &pack_bytes[data_end..] {
        return Err(GitSyncError::InvalidPack(
            "pack trailer checksum mismatch".into(),
        ));
    }

    let mut pos = 12usize;
    let mut collector =
        PackMetadataCollector::new(hash_kind, wanted_config_blobs, pack_bytes.len());
    let mut scratch_out = vec![0u8; 65_536];

    for _ in 0..obj_count {
        let obj_offset = pos;
        let (raw_type, declared_size, consumed) =
            decode_pack_obj_header(&pack_bytes[pos..data_end])?;
        pos += consumed;
        let kind = GitPackObjType::from_u8(raw_type)?;
        let tail = &pack_bytes[pos..data_end];

        let advanced = match kind {
            GitPackObjType::OfsDelta => {
                collector.handle_ofs_delta(tail, obj_offset, declared_size)?
            }
            GitPackObjType::RefDelta => {
                collector.handle_ref_delta(tail, obj_offset, declared_size, hash_len)?
            }
            GitPackObjType::Blob => {
                let (blob_oid, maybe_bytes, c) = inflate_blob_streaming_or_discard(
                    tail,
                    hash_kind,
                    declared_size,
                    wanted_config_blobs,
                    &mut scratch_out,
                )?;
                if let Some(bytes) = maybe_bytes {
                    collector.record(GitPackObjType::Blob, blob_oid, obj_offset, bytes);
                } else {
                    collector.record_discarded(obj_offset, Some(blob_oid), declared_size);
                }
                c
            }
            GitPackObjType::Commit | GitPackObjType::Tree | GitPackObjType::Tag => {
                let (raw, c) = inflate_bounded_vec(tail, declared_size as usize)?;
                let oid = try_compute_git_object_id(hash_kind, kind, &raw)?;
                collector.record(kind, oid, obj_offset, raw);
                c
            }
        };
        pos += advanced;
    }

    Ok(collector.meta)
}

struct StoredObj {
    kind: GitPackObjType,
    data: Vec<u8>,
}

struct PackMetadataCollector<'a> {
    hash_kind: HashKind,
    wanted_config_blobs: &'a HashSet<ObjectId>,
    meta: ParsedPackMetadata,
    by_offset: HashMap<usize, StoredObj>,
    by_oid: HashMap<ObjectId, StoredObj>,
    discarded_blob_offsets: HashSet<usize>,
    discarded_blob_oids: HashSet<ObjectId>,
    had_discarded_ofs_delta_blob: bool,
}

impl<'a> PackMetadataCollector<'a> {
    fn new(
        hash_kind: HashKind,
        wanted_config_blobs: &'a HashSet<ObjectId>,
        pack_bytes_read: usize,
    ) -> Self {
        Self {
            hash_kind,
            wanted_config_blobs,
            meta: ParsedPackMetadata {
                pack_bytes_read,
                ..Default::default()
            },
            by_offset: HashMap::new(),
            by_oid: HashMap::new(),
            discarded_blob_offsets: HashSet::new(),
            discarded_blob_oids: HashSet::new(),
            had_discarded_ofs_delta_blob: false,
        }
    }

    fn record_discarded(&mut self, offset: usize, oid: Option<ObjectId>, size: u64) {
        self.discarded_blob_offsets.insert(offset);
        if let Some(o) = oid {
            self.discarded_blob_oids.insert(o);
        }
        self.meta.discarded_blob_count += 1;
        self.meta.discarded_blob_bytes += size;
    }

    fn record(&mut self, kind: GitPackObjType, oid: ObjectId, offset: usize, data: Vec<u8>) {
        match kind {
            GitPackObjType::Commit => {
                self.meta.commits.insert(oid, data.clone());
            }
            GitPackObjType::Tree => {
                self.meta.trees.insert(oid, data.clone());
            }
            GitPackObjType::Blob if self.wanted_config_blobs.contains(&oid) => {
                self.meta.config_blobs.insert(oid, data.clone());
            }
            _ => return,
        }
        self.by_offset.insert(
            offset,
            StoredObj {
                kind,
                data: data.clone(),
            },
        );
        self.by_oid.insert(oid, StoredObj { kind, data });
    }

    fn resolve_delta(
        &mut self,
        base_kind: GitPackObjType,
        base_data: &[u8],
        delta: &[u8],
        obj_offset: usize,
    ) -> Result<(), GitSyncError> {
        let resolved = apply_git_delta(base_data, delta)?;
        let oid = try_compute_git_object_id(self.hash_kind, base_kind, &resolved)?;
        if base_kind == GitPackObjType::Blob && !self.wanted_config_blobs.contains(&oid) {
            self.record_discarded(obj_offset, Some(oid), resolved.len() as u64);
        } else {
            self.record(base_kind, oid, obj_offset, resolved);
        }
        Ok(())
    }

    fn handle_ofs_delta(
        &mut self,
        tail: &[u8],
        obj_offset: usize,
        declared_size: u64,
    ) -> Result<usize, GitSyncError> {
        let (rel_off, off_len) = decode_ofs_delta_offset(tail)?;
        let base_offset = obj_offset
            .checked_sub(rel_off)
            .ok_or_else(|| GitSyncError::InvalidPack("OFS_DELTA base offset underflow".into()))?;
        let (delta, c) = inflate_bounded_vec(&tail[off_len..], declared_size as usize)?;
        if let Some(base) = self.by_offset.get(&base_offset) {
            let (kind, data) = (base.kind, base.data.clone());
            self.resolve_delta(kind, &data, &delta, obj_offset)?;
        } else if self.discarded_blob_offsets.contains(&base_offset) {
            self.had_discarded_ofs_delta_blob = true;
            self.record_discarded(obj_offset, None, declared_size);
        } else {
            return Err(GitSyncError::InvalidPack(format!(
                "unresolved OFS_DELTA base at offset {base_offset}; refusing to drop potential commit/tree"
            )));
        }
        Ok(off_len + c)
    }

    fn handle_ref_delta(
        &mut self,
        tail: &[u8],
        obj_offset: usize,
        declared_size: u64,
        hash_len: usize,
    ) -> Result<usize, GitSyncError> {
        if tail.len() < hash_len {
            return Err(GitSyncError::InvalidPack(
                "truncated REF_DELTA base oid".into(),
            ));
        }
        let base_oid = ObjectId::from_bytes_or_panic(&tail[..hash_len]);
        let (delta, c) = inflate_bounded_vec(&tail[hash_len..], declared_size as usize)?;
        if let Some(base) = self.by_oid.get(&base_oid) {
            let (kind, data) = (base.kind, base.data.clone());
            self.resolve_delta(kind, &data, &delta, obj_offset)?;
        } else if self.discarded_blob_oids.contains(&base_oid) || self.had_discarded_ofs_delta_blob
        {
            self.record_discarded(obj_offset, None, declared_size);
        } else {
            return Err(GitSyncError::InvalidPack(format!(
                "unresolved REF_DELTA base {base_oid}; refusing to drop potential commit/tree"
            )));
        }
        Ok(hash_len + c)
    }
}

pub fn try_compute_git_object_id(
    hash_kind: HashKind,
    kind: GitPackObjType,
    data: &[u8],
) -> Result<ObjectId, GitSyncError> {
    let type_name = match kind {
        GitPackObjType::Commit => "commit",
        GitPackObjType::Tree => "tree",
        GitPackObjType::Blob => "blob",
        GitPackObjType::Tag => "tag",
        _ => "blob",
    };
    let mut h = gix_hash::hasher(hash_kind);
    h.update(format!("{type_name} {}\0", data.len()).as_bytes());
    h.update(data);
    h.try_finalize()
        .map_err(|e| GitSyncError::InvalidPack(format!("git object hash failed: {e}")))
}

fn decode_pack_obj_header(input: &[u8]) -> Result<(u8, u64, usize), GitSyncError> {
    if input.is_empty() {
        return Err(GitSyncError::InvalidPack("truncated object header".into()));
    }
    let first = input[0];
    let obj_type = (first >> 4) & 0x07;
    let mut size = u64::from(first & 0x0F);
    let mut shift = 4u32;
    let mut idx = 1usize;
    let mut cont = (first & 0x80) != 0;
    while cont {
        if idx >= input.len() || shift >= 64 {
            return Err(GitSyncError::InvalidPack("invalid varint header".into()));
        }
        let b = input[idx];
        idx += 1;
        size |= u64::from(b & 0x7F) << shift;
        shift += 7;
        cont = (b & 0x80) != 0;
    }
    Ok((obj_type, size, idx))
}

fn decode_ofs_delta_offset(input: &[u8]) -> Result<(usize, usize), GitSyncError> {
    if input.is_empty() {
        return Err(GitSyncError::InvalidPack(
            "truncated OFS_DELTA offset".into(),
        ));
    }
    let mut idx = 0usize;
    let mut c = input[idx];
    idx += 1;
    let mut off = usize::from(c & 0x7F);
    while (c & 0x80) != 0 {
        if idx >= input.len() {
            return Err(GitSyncError::InvalidPack(
                "truncated OFS_DELTA varint".into(),
            ));
        }
        c = input[idx];
        idx += 1;
        off = off
            .checked_add(1)
            .and_then(|v| v.checked_shl(7))
            .ok_or_else(|| GitSyncError::InvalidPack("OFS_DELTA offset overflow".into()))?
            | usize::from(c & 0x7F);
    }
    Ok((off, idx))
}

fn inflate_bounded_vec(
    input: &[u8],
    expected_size: usize,
) -> Result<(Vec<u8>, usize), GitSyncError> {
    if expected_size > MAX_STRUCTURAL_OBJECT_BYTES {
        return Err(GitSyncError::PackCircuitBreakerTripped {
            bytes: expected_size,
            limit: MAX_STRUCTURAL_OBJECT_BYTES,
        });
    }
    let mut out = vec![0u8; expected_size];
    let mut dec = Decompress::new(true);
    let mut in_pos = 0usize;
    let mut out_pos = 0usize;
    loop {
        let before_in = dec.total_in();
        let before_out = dec.total_out();
        let status = dec
            .decompress(&input[in_pos..], &mut out[out_pos..], FlushDecompress::None)
            .map_err(|e| GitSyncError::InvalidPack(format!("inflate failed: {e}")))?;
        in_pos += (dec.total_in() - before_in) as usize;
        out_pos += (dec.total_out() - before_out) as usize;
        match status {
            FlateStatus::StreamEnd => break,
            FlateStatus::Ok | FlateStatus::BufError => {
                if in_pos >= input.len() && out_pos < expected_size {
                    return Err(GitSyncError::InvalidPack("truncated zlib stream".into()));
                }
                if out_pos == out.len() {
                    // Guard against mismatched expected_size
                    return Err(GitSyncError::InvalidPack(
                        "zlib output exceeded header size".into(),
                    ));
                }
            }
        }
    }
    if out_pos != expected_size {
        return Err(GitSyncError::InvalidPack(
            "zlib output shorter than header size".into(),
        ));
    }
    Ok((out, in_pos))
}

fn inflate_blob_streaming_or_discard(
    input: &[u8],
    hash_kind: HashKind,
    declared_size: u64,
    wanted_config_blobs: &HashSet<ObjectId>,
    scratch: &mut [u8],
) -> Result<(ObjectId, Option<Vec<u8>>, usize), GitSyncError> {
    if declared_size > MAX_DISCARDED_BLOB_BYTES {
        return Err(GitSyncError::PackCircuitBreakerTripped {
            bytes: usize::try_from(declared_size).unwrap_or(usize::MAX),
            limit: MAX_DISCARDED_BLOB_BYTES as usize,
        });
    }
    let mut dec = Decompress::new(true);
    let mut hasher = gix_hash::hasher(hash_kind);
    hasher.update(format!("blob {declared_size}\0").as_bytes());
    let mut retain_small =
        declared_size <= MAX_CONFIG_BLOB_BYTES as u64 && !wanted_config_blobs.is_empty();
    let mut retained = if retain_small {
        Vec::with_capacity(declared_size as usize)
    } else {
        Vec::new()
    };

    let mut in_pos = 0usize;
    loop {
        let before_in = dec.total_in();
        let before_out = dec.total_out();
        let status = dec
            .decompress(&input[in_pos..], scratch, FlushDecompress::None)
            .map_err(|e| GitSyncError::InvalidPack(format!("blob inflate failed: {e}")))?;
        in_pos += (dec.total_in() - before_in) as usize;
        let produced = (dec.total_out() - before_out) as usize;
        if dec.total_out() > declared_size {
            return Err(GitSyncError::InvalidPack(
                "blob zlib output exceeded declared size".into(),
            ));
        }
        if produced > 0 {
            hasher.update(&scratch[..produced]);
            if retain_small {
                if retained.len() + produced <= MAX_CONFIG_BLOB_BYTES {
                    retained.extend_from_slice(&scratch[..produced]);
                } else {
                    retain_small = false;
                    retained.clear();
                }
            }
        }
        match status {
            FlateStatus::StreamEnd => break,
            FlateStatus::Ok | FlateStatus::BufError => {
                if produced == 0 && in_pos >= input.len() {
                    return Err(GitSyncError::InvalidPack(
                        "truncated blob zlib stream".into(),
                    ));
                }
            }
        }
    }
    if dec.total_out() != declared_size {
        return Err(GitSyncError::InvalidPack(
            "blob zlib output size mismatch".into(),
        ));
    }
    let oid = hasher
        .try_finalize()
        .map_err(|e| GitSyncError::InvalidPack(e.to_string()))?;
    if retain_small && wanted_config_blobs.contains(&oid) {
        Ok((oid, Some(retained), in_pos))
    } else {
        Ok((oid, None, in_pos))
    }
}

/// Applies Git pack delta instructions (`OFS_DELTA` / `REF_DELTA`) for `COMMIT`/`TREE` reconstruction.
pub fn apply_git_delta(base: &[u8], delta: &[u8]) -> Result<Vec<u8>, GitSyncError> {
    let mut pos = 0usize;
    let (base_len, c1) = read_delta_varint(delta)?;
    pos += c1;
    if base_len != base.len() {
        return Err(GitSyncError::InvalidPack(
            "delta base length mismatch".into(),
        ));
    }
    let (target_len, c2) = read_delta_varint(&delta[pos..])?;
    pos += c2;
    if target_len > MAX_STRUCTURAL_OBJECT_BYTES {
        return Err(GitSyncError::PackCircuitBreakerTripped {
            bytes: target_len,
            limit: MAX_STRUCTURAL_OBJECT_BYTES,
        });
    }

    let mut out = Vec::with_capacity(target_len);
    while pos < delta.len() {
        let cmd = delta[pos];
        pos += 1;
        if (cmd & 0x80) != 0 {
            let (cp_off, cp_len) = read_delta_copy_params(cmd, delta, &mut pos)?;
            let cp_end = cp_off
                .checked_add(cp_len)
                .ok_or_else(|| GitSyncError::InvalidPack("delta copy range overflow".into()))?;
            let slice = base
                .get(cp_off..cp_end)
                .ok_or_else(|| GitSyncError::InvalidPack("delta copy out of base bounds".into()))?;
            if out
                .len()
                .checked_add(slice.len())
                .is_none_or(|n| n > target_len)
            {
                return Err(GitSyncError::InvalidPack(
                    "delta copy exceeds target length".into(),
                ));
            }
            out.extend_from_slice(slice);
        } else if cmd > 0 {
            let len = usize::from(cmd);
            let end = pos
                .checked_add(len)
                .ok_or_else(|| GitSyncError::InvalidPack("delta insert range overflow".into()))?;
            let slice = delta
                .get(pos..end)
                .ok_or_else(|| GitSyncError::InvalidPack("delta insert out of bounds".into()))?;
            if out
                .len()
                .checked_add(slice.len())
                .is_none_or(|n| n > target_len)
            {
                return Err(GitSyncError::InvalidPack(
                    "delta insert exceeds target length".into(),
                ));
            }
            out.extend_from_slice(slice);
            pos = end;
        } else {
            return Err(GitSyncError::InvalidPack("reserved delta opcode 0".into()));
        }
    }
    if out.len() != target_len {
        return Err(GitSyncError::InvalidPack(
            "delta target length mismatch".into(),
        ));
    }
    Ok(out)
}

fn read_delta_copy_params(
    cmd: u8,
    delta: &[u8],
    pos: &mut usize,
) -> Result<(usize, usize), GitSyncError> {
    let mut cp_off = 0usize;
    let mut cp_len = 0usize;
    for i in 0..4 {
        if (cmd & (1 << i)) != 0 {
            let b = *delta
                .get(*pos)
                .ok_or_else(|| GitSyncError::InvalidPack("truncated delta copy offset".into()))?;
            cp_off |= usize::from(b) << (i * 8);
            *pos += 1;
        }
    }
    for i in 0..3 {
        if (cmd & (1 << (4 + i))) != 0 {
            let b = *delta
                .get(*pos)
                .ok_or_else(|| GitSyncError::InvalidPack("truncated delta copy size".into()))?;
            cp_len |= usize::from(b) << (i * 8);
            *pos += 1;
        }
    }
    if cp_len == 0 {
        cp_len = 0x10000;
    }
    Ok((cp_off, cp_len))
}

fn read_delta_varint(input: &[u8]) -> Result<(usize, usize), GitSyncError> {
    let mut val = 0usize;
    let mut shift = 0u32;
    for (idx, &b) in input.iter().enumerate() {
        val |= usize::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            return Ok((val, idx + 1));
        }
        shift += 7;
        if shift >= 64 {
            break;
        }
    }
    Err(GitSyncError::InvalidPack("invalid delta varint".into()))
}
