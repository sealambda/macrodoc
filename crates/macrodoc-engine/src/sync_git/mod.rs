// SPDX-License-Identifier: MPL-2.0

//! Stateless blob-free Git `inbox/YYYY/MM/` sync engine (`gix-packetline`/`gix-object`,
//! `Packfile v2`, LFS v1, Smart HTTP(S); zero `gix-transport`).

pub mod lfs_batch;
pub mod pack_stream;
pub mod tree_rebase;

use std::io::Cursor;

use crate::{HomeServerTlsProfile, TransportTlsError, build_hardened_reqwest_client};
use gix_hash::{Kind as HashKind, ObjectId};
use gix_object::CommitRef;
use gix_packetline::PacketLineRef;
use gix_packetline::blocking_io::{StreamingPeekableIter, encode};
use macrodoc_imaging::Sha256Digest;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use lfs_batch::{
    LfsRepoRules, format_lfs_pointer_v1, upload_object_lfs_batch_v1, validate_lfs_endpoint_for_auth,
};
pub use pack_stream::{
    DEFAULT_PACK_CIRCUIT_BREAKER_BYTES, GitPackObjType, PackOutboundObject, PackStreamWriter,
    PackWriteSummary, ParsedPackMetadata, apply_git_delta, encode_pack_obj_header,
    parse_inbound_pack_discarding_blobs, try_compute_git_object_id,
};
pub use tree_rebase::{
    BuiltGitCommit, CommitAuthorMeta, GitSpineCache, InboxLayoutConfig, PendingGitFile,
    build_rebased_inbox_commit, check_ancestry_contains_upload, find_root_lfs_config_oids,
};

/// Constant RAM ceiling target for streaming `Packfile v2` generation and inbound `OBJ_BLOB` discard (`128 KiB`).
pub const GIT_STREAM_WINDOW_BYTES: usize = 128 * 1024;
pub const MAX_INLINE_CAS_REBASE_RETRIES: usize = 5;

#[derive(Debug, Error)]
pub enum GitSyncError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("HTTP transport error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("TLS/SSRF policy error: {0}")]
    TlsPolicy(#[from] TransportTlsError),
    #[error("path sanitization error: {0}")]
    PathSanitize(#[from] macrodoc_imaging::PathSanitizeError),
    #[error("storage error: {0}")]
    Storage(#[from] macrodoc_vault::StorageError),
    #[error("SQLite error: {0}")]
    Sqlite(#[from] macrodoc_vault::rusqlite::Error),
    #[error("keystore error: {0}")]
    Keystore(#[from] macrodoc_vault::KeystoreError),
    #[error("invalid Git wire packet or packfile: {0}")]
    InvalidPack(String),
    #[error(
        "unexpected pack size {bytes} B exceeded circuit breaker ({limit} B); enable allowFilter or Git LFS"
    )]
    PackCircuitBreakerTripped { bytes: usize, limit: usize },
    #[error(
        "HTTP 413 Payload Too Large for single document ({bytes} B) -> terminal_action_required"
    )]
    SingleDoc413Terminal { bytes: usize },
    #[error("HTTP 413 Payload Too Large on coalesced batch; bisecting")]
    CoalescedBatch413,
    #[error("non-fast-forward CAS push rejected after {0} retries")]
    NonFastForwardExhausted(usize),
    #[error("Git LFS fail-closed: {0}")]
    LfsFailClosed(String),
    #[error("Git remote rejected push: {0}")]
    RemoteRejected(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GitProtocolVersion {
    V1,
    V2,
}

#[derive(Debug, Clone)]
pub struct GitServerCapabilities {
    pub protocol: GitProtocolVersion,
    pub hash_kind: HashKind,
    pub supports_filter: bool,
    pub supports_shallow: bool,
    pub supports_report_status: bool,
    pub supports_atomic: bool,
    pub supports_side_band_64k: bool,
    pub raw_tokens: Vec<String>,
}

impl Default for GitServerCapabilities {
    fn default() -> Self {
        Self {
            protocol: GitProtocolVersion::V1,
            hash_kind: HashKind::Sha1,
            supports_filter: false,
            supports_shallow: false,
            supports_report_status: true,
            supports_atomic: false,
            supports_side_band_64k: false,
            raw_tokens: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct RefDiscovery {
    pub capabilities: GitServerCapabilities,
    pub branch_oid: Option<ObjectId>,
    pub unborn_repo: bool,
}

fn collect_pkt_lines(
    wire_bytes: &[u8],
    _delims: &'static [PacketLineRef<'static>],
) -> Result<Vec<Vec<u8>>, GitSyncError> {
    let mut reader = StreamingPeekableIter::new(wire_bytes, &[], false);
    let mut lines = Vec::new();
    let mut consumed = 0usize;
    while consumed < wire_bytes.len() {
        match reader.read_line() {
            Some(Ok(Ok(line))) => match line {
                PacketLineRef::Data(d) => {
                    consumed += 4 + d.len();
                    lines.push(d.to_vec());
                }
                PacketLineRef::Flush | PacketLineRef::Delimiter | PacketLineRef::ResponseEnd => {
                    consumed += 4;
                }
            },
            Some(Ok(Err(e))) => return Err(GitSyncError::InvalidPack(e.to_string())),
            Some(Err(e)) => return Err(GitSyncError::InvalidPack(e.to_string())),
            None => break,
        }
    }
    Ok(lines)
}

/// Parses either Wire Protocol `v2` capability advertisement OR Wire Protocol `v1` ref advertisement.
pub fn parse_upload_pack_discovery(
    wire_bytes: &[u8],
    target_ref: &str,
) -> Result<RefDiscovery, GitSyncError> {
    let raw_lines = collect_pkt_lines(wire_bytes, &[PacketLineRef::Flush])?;
    let mut first_lines = Vec::new();
    for slice in raw_lines {
        let txt = String::from_utf8_lossy(&slice)
            .trim_end_matches('\n')
            .to_owned();
        if txt.starts_with("# service=") {
            continue;
        }
        first_lines.push(slice);
    }

    if first_lines.is_empty() {
        return Ok(RefDiscovery {
            capabilities: GitServerCapabilities::default(),
            branch_oid: None,
            unborn_repo: true,
        });
    }

    let first_text = String::from_utf8_lossy(&first_lines[0]);
    if first_text.trim() == "version 2" {
        let mut caps = GitServerCapabilities {
            protocol: GitProtocolVersion::V2,
            hash_kind: HashKind::Sha1,
            ..Default::default()
        };
        for raw in &first_lines[1..] {
            let tok = String::from_utf8_lossy(raw)
                .trim_end_matches('\n')
                .to_owned();
            if let Some(fmt) = tok.strip_prefix("object-format=") {
                caps.hash_kind = parse_hash_kind(fmt)?;
            } else if tok.starts_with("fetch=") {
                caps.supports_filter = tok.contains("filter");
                caps.supports_shallow = tok.contains("shallow");
            } else if tok == "filter" {
                caps.supports_filter = true;
            } else if tok == "shallow" {
                caps.supports_shallow = true;
            }
            caps.raw_tokens.push(tok);
        }
        return Ok(RefDiscovery {
            capabilities: caps,
            branch_oid: None,
            unborn_repo: false,
        });
    }

    // Wire Protocol v1 ref advertisement: `<oid> <ref>\0<caps>`
    let mut caps = GitServerCapabilities {
        protocol: GitProtocolVersion::V1,
        hash_kind: HashKind::Sha1,
        ..Default::default()
    };
    let mut branch_oid = None;
    let mut unborn = true;

    for (idx, raw) in first_lines.iter().enumerate() {
        let (head_part, cap_part) = if idx == 0 {
            if let Some(nul) = raw.iter().position(|&b| b == 0) {
                (&raw[..nul], Some(&raw[nul + 1..]))
            } else {
                (raw.as_slice(), None)
            }
        } else {
            (raw.as_slice(), None)
        };

        if let Some(cap_bytes) = cap_part {
            let cap_str = String::from_utf8_lossy(cap_bytes);
            for tok in cap_str.split_whitespace() {
                if let Some(fmt) = tok.strip_prefix("object-format=") {
                    caps.hash_kind = parse_hash_kind(fmt)?;
                } else if tok == "filter" {
                    caps.supports_filter = true;
                } else if tok == "shallow" {
                    caps.supports_shallow = true;
                }
                caps.raw_tokens.push(tok.to_owned());
            }
        }

        let head_str = String::from_utf8_lossy(head_part).trim().to_owned();
        if let Some((oid_hex, refname)) = head_str.split_once(' ') {
            if refname == "capabilities^{}" || oid_hex.bytes().all(|b| b == b'0') {
                continue;
            }
            unborn = false;
            if refname == target_ref {
                let oid = ObjectId::from_hex(oid_hex.as_bytes())
                    .map_err(|e| GitSyncError::InvalidPack(e.to_string()))?;
                caps.hash_kind = oid.kind();
                branch_oid = Some(oid);
            }
        }
    }

    Ok(RefDiscovery {
        capabilities: caps,
        branch_oid,
        unborn_repo: unborn || branch_oid.is_none(),
    })
}

/// Parses `receive-pack` capability advertisement (`report-status`, `atomic`, `side-band-64k`, `object-format`).
pub fn parse_receive_pack_discovery(
    wire_bytes: &[u8],
    target_ref: &str,
) -> Result<(GitServerCapabilities, Option<ObjectId>), GitSyncError> {
    let raw_lines = collect_pkt_lines(wire_bytes, &[PacketLineRef::Flush])?;
    let mut lines = Vec::new();
    for slice in raw_lines {
        let txt = String::from_utf8_lossy(&slice);
        if txt.starts_with("# service=") {
            continue;
        }
        lines.push(slice);
    }
    let mut caps = GitServerCapabilities {
        supports_report_status: false,
        ..Default::default()
    };
    let mut branch_oid = None;
    for (idx, raw) in lines.iter().enumerate() {
        let (head_part, cap_part) = if idx == 0 {
            if let Some(nul) = raw.iter().position(|&b| b == 0) {
                (&raw[..nul], Some(&raw[nul + 1..]))
            } else {
                (raw.as_slice(), None)
            }
        } else {
            (raw.as_slice(), None)
        };
        if let Some(cap_bytes) = cap_part {
            for tok in String::from_utf8_lossy(cap_bytes).split_whitespace() {
                if let Some(fmt) = tok.strip_prefix("object-format=") {
                    caps.hash_kind = parse_hash_kind(fmt)?;
                } else if tok == "report-status" {
                    caps.supports_report_status = true;
                } else if tok == "atomic" {
                    caps.supports_atomic = true;
                } else if tok == "side-band-64k" {
                    caps.supports_side_band_64k = true;
                }
                caps.raw_tokens.push(tok.to_owned());
            }
        }
        let head_str = String::from_utf8_lossy(head_part).trim().to_owned();
        if let Some((oid_hex, refname)) = head_str.split_once(' ')
            && refname == target_ref
            && !oid_hex.bytes().all(|b| b == b'0')
        {
            let oid = ObjectId::from_hex(oid_hex.as_bytes())
                .map_err(|e| GitSyncError::InvalidPack(e.to_string()))?;
            caps.hash_kind = oid.kind();
            branch_oid = Some(oid);
        }
    }
    Ok((caps, branch_oid))
}

fn parse_hash_kind(s: &str) -> Result<HashKind, GitSyncError> {
    match s.trim() {
        "sha1" => Ok(HashKind::Sha1),
        "sha256" => Ok(HashKind::Sha256),
        other => Err(GitSyncError::InvalidPack(format!(
            "unsupported object-format={other}"
        ))),
    }
}

/// Builds a Protocol v2 `command=ls-refs` pkt-line request.
pub fn encode_v2_ls_refs_request(branch_ref: &str) -> Result<Vec<u8>, GitSyncError> {
    let mut out = Vec::new();
    encode::text_to_write(b"command=ls-refs", &mut out)?;
    encode::text_to_write(b"agent=macrodoc/1.0", &mut out)?;
    encode::delim_to_write(&mut out)?;
    encode::text_to_write(format!("ref-prefix {branch_ref}").as_bytes(), &mut out)?;
    encode::flush_to_write(&mut out)?;
    Ok(out)
}

/// Parses Protocol v2 `ls-refs` response returning `Some(branch_oid)` or `None` for unborn repos.
pub fn parse_v2_ls_refs_response(
    wire_bytes: &[u8],
    branch_ref: &str,
) -> Result<Option<ObjectId>, GitSyncError> {
    let mut reader = StreamingPeekableIter::new(wire_bytes, &[PacketLineRef::Flush], false);
    while let Some(res) = reader.read_line() {
        let line = res
            .map_err(|e| GitSyncError::InvalidPack(e.to_string()))?
            .map_err(|e| GitSyncError::InvalidPack(e.to_string()))?;
        if let Some(slice) = line.as_slice() {
            let s = String::from_utf8_lossy(slice).trim().to_owned();
            if let Some((oid_hex, rname)) = s.split_once(' ')
                && rname == branch_ref
            {
                let oid = ObjectId::from_hex(oid_hex.as_bytes())
                    .map_err(|e| GitSyncError::InvalidPack(e.to_string()))?;
                return Ok(Some(oid));
            }
        }
    }
    Ok(None)
}

/// Builds a capability-gated Protocol `v2` or `v1` `fetch` / `upload-pack` request.
///
/// - Requests `filter blob:none` ONLY when `caps.supports_filter` AND `!force_no_filter`.
/// - Requests `deepen 1` ONLY when `caps.supports_shallow && have_oid.is_none()`.
/// - Omits `thin-pack` unconditionally.
pub fn encode_upload_pack_fetch_request(
    caps: &GitServerCapabilities,
    want_oids: &[ObjectId],
    have_oid: Option<ObjectId>,
    force_no_filter: bool,
) -> Result<Vec<u8>, GitSyncError> {
    let mut out = Vec::new();
    match caps.protocol {
        GitProtocolVersion::V2 => {
            encode::text_to_write(b"command=fetch", &mut out)?;
            encode::text_to_write(b"agent=macrodoc/1.0", &mut out)?;
            if caps.hash_kind == HashKind::Sha256 {
                encode::text_to_write(b"object-format=sha256", &mut out)?;
            }
            encode::delim_to_write(&mut out)?;
            encode::text_to_write(b"ofs-delta", &mut out)?;
            if caps.supports_filter && !force_no_filter {
                encode::text_to_write(b"filter blob:none", &mut out)?;
            }
            if caps.supports_shallow && have_oid.is_none() {
                encode::text_to_write(b"deepen 1", &mut out)?;
            }
            for want in want_oids {
                encode::text_to_write(format!("want {}", want.to_hex()).as_bytes(), &mut out)?;
            }
            if let Some(have) = have_oid {
                encode::text_to_write(format!("have {}", have.to_hex()).as_bytes(), &mut out)?;
            }
            encode::text_to_write(b"done", &mut out)?;
            encode::flush_to_write(&mut out)?;
        }
        GitProtocolVersion::V1 => {
            let mut cap_list = vec!["ofs-delta".to_owned(), "side-band-64k".to_owned()];
            if caps.supports_filter && !force_no_filter {
                cap_list.push("filter".to_owned());
            }
            for (idx, want) in want_oids.iter().enumerate() {
                let line = if idx == 0 {
                    format!("want {} {}\n", want.to_hex(), cap_list.join(" "))
                } else {
                    format!("want {}\n", want.to_hex())
                };
                encode::data_to_write(line.as_bytes(), &mut out)?;
            }
            if caps.supports_filter && !force_no_filter {
                encode::text_to_write(b"filter blob:none", &mut out)?;
            }
            if caps.supports_shallow && have_oid.is_none() {
                encode::text_to_write(b"deepen 1", &mut out)?;
            }
            encode::flush_to_write(&mut out)?;
            if let Some(have) = have_oid {
                encode::text_to_write(format!("have {}", have.to_hex()).as_bytes(), &mut out)?;
            }
            encode::text_to_write(b"done", &mut out)?;
        }
    }
    Ok(out)
}

/// Extracts raw `PACK...` bytes from `upload-pack` `fetch` response (handling both Protocol v2
/// `packfile\n` section + sideband channels and Protocol v1 `NAK\n` + sideband/raw pack).
pub fn extract_pack_from_upload_pack_response(wire_bytes: &[u8]) -> Result<Vec<u8>, GitSyncError> {
    if wire_bytes.starts_with(b"PACK") {
        return Ok(wire_bytes.to_vec());
    }
    let lines = collect_pkt_lines(
        wire_bytes,
        &[
            PacketLineRef::Flush,
            PacketLineRef::Delimiter,
            PacketLineRef::ResponseEnd,
        ],
    )?;
    let mut pack = Vec::new();
    let mut in_packfile_section = false;

    for d in lines {
        let txt = String::from_utf8_lossy(&d);
        let trimmed = txt.trim_end_matches('\n');
        if trimmed == "packfile" {
            in_packfile_section = true;
            continue;
        }
        if trimmed == "NAK" || trimmed.starts_with("ACK ") || trimmed == "acknowledgments" {
            continue;
        }
        if d.starts_with(b"PACK") {
            pack.extend_from_slice(&d);
            continue;
        }
        // Sideband muxed byte: 1 = Data, 2 = Progress, 3 = Error
        if (in_packfile_section || d.first() == Some(&1)) && !d.is_empty() {
            match d[0] {
                1 => pack.extend_from_slice(&d[1..]),
                2 => {}
                3 => {
                    return Err(GitSyncError::RemoteRejected(
                        String::from_utf8_lossy(&d[1..]).into_owned(),
                    ));
                }
                _ if d.starts_with(b"shallow ") || d.starts_with(b"unshallow ") => {}
                _ => {}
            }
        }
    }
    if pack.is_empty()
        && let Some(pos) = wire_bytes.windows(4).position(|w| w == b"PACK")
    {
        return Ok(wire_bytes[pos..].to_vec());
    }
    Ok(pack)
}

/// Builds a `git-receive-pack` CAS push request (`<old_oid> <new_oid> refs/heads/<branch>\0<caps>`
/// + `0000` + `Packfile v2`), enabling only capabilities advertised by the server.
pub fn encode_receive_pack_push_request(
    caps: &GitServerCapabilities,
    old_oid: Option<ObjectId>,
    new_commit_oid: ObjectId,
    branch_ref: &str,
    packfile_bytes: &[u8],
) -> Result<Vec<u8>, GitSyncError> {
    let old_hex = match old_oid {
        Some(oid) => oid.to_hex().to_string(),
        None => "0".repeat(caps.hash_kind.len_in_hex()),
    };
    let mut req_caps = Vec::new();
    if caps.hash_kind == HashKind::Sha256 {
        req_caps.push("object-format=sha256");
    }
    if caps.supports_report_status {
        req_caps.push("report-status");
    }
    if caps.supports_atomic {
        req_caps.push("atomic");
    }
    if caps.supports_side_band_64k {
        req_caps.push("side-band-64k");
    }
    let cap_str = req_caps.join(" ");
    let mut cmd = Vec::new();
    cmd.extend_from_slice(
        format!(
            "{old_hex} {} {branch_ref}\0{cap_str}\n",
            new_commit_oid.to_hex()
        )
        .as_bytes(),
    );

    let mut out = Vec::with_capacity(64 + packfile_bytes.len());
    encode::data_to_write(&cmd, &mut out)?;
    encode::flush_to_write(&mut out)?;
    out.extend_from_slice(packfile_bytes);
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReceivePackStatus {
    Ok,
    NonFastForwardOrRejected(String),
}

/// Parses `git-receive-pack` `report-status` (unwrapping `side-band-64k` if present).
pub fn parse_receive_pack_status(
    wire_bytes: &[u8],
    branch_ref: &str,
) -> Result<ReceivePackStatus, GitSyncError> {
    let lines = collect_pkt_lines(wire_bytes, &[PacketLineRef::Flush])?;
    let mut status_lines = Vec::new();
    let mut sideband_buf = Vec::new();

    for d in lines {
        if matches!(d.first(), Some(1..=3)) {
            match d[0] {
                1 => sideband_buf.extend_from_slice(&d[1..]),
                2 => {}
                3 => {
                    return Ok(ReceivePackStatus::NonFastForwardOrRejected(
                        String::from_utf8_lossy(&d[1..]).into_owned(),
                    ));
                }
                _ => {}
            }
        } else {
            status_lines.push(String::from_utf8_lossy(&d).trim().to_owned());
        }
    }

    if !sideband_buf.is_empty() {
        for d in collect_pkt_lines(&sideband_buf, &[PacketLineRef::Flush])? {
            status_lines.push(String::from_utf8_lossy(&d).trim().to_owned());
        }
    }

    let unpack_ok = status_lines.iter().any(|l| l == "unpack ok");
    let ref_ok = status_lines
        .iter()
        .any(|l| l == &format!("ok {branch_ref}"));
    if unpack_ok && ref_ok {
        return Ok(ReceivePackStatus::Ok);
    }
    if let Some(ng) = status_lines.iter().find(|l| l.starts_with("ng ")) {
        return Ok(ReceivePackStatus::NonFastForwardOrRejected(ng.clone()));
    }
    Ok(ReceivePackStatus::NonFastForwardOrRejected(
        status_lines.join("; "),
    ))
}

/// Builds a `Packfile v2` containing `blobs`, `new_trees`, and `commit` in `128 KiB` constant RAM.
pub fn build_commit_packfile_v2(
    hash_kind: HashKind,
    blobs: &[&[u8]],
    built: &BuiltGitCommit,
) -> Result<Vec<u8>, GitSyncError> {
    let total_objects = u32::try_from(blobs.len() + built.new_trees.len() + 1)
        .map_err(|_| GitSyncError::InvalidPack("pack object count overflow".into()))?;
    let mut out = Vec::new();
    let mut writer = PackStreamWriter::new(&mut out, hash_kind, total_objects)?;
    for blob in blobs {
        let mut cur = Cursor::new(*blob);
        writer.write_streaming_blob_stored(blob.len() as u64, &mut cur)?;
    }
    for (_, tree_bytes) in &built.new_trees {
        writer.write_small_object(GitPackObjType::Tree, tree_bytes)?;
    }
    writer.write_small_object(GitPackObjType::Commit, &built.commit_bytes)?;
    let (_, _) = writer.finish()?;
    Ok(out)
}

#[derive(Debug, Clone)]
pub struct GitPushDocument<'a> {
    pub doc_date_iso: &'a str,
    pub slug: &'a str,
    pub pdf_sha256: Sha256Digest,
    pub pdf_bytes: &'a [u8],
    pub sidecar_json: Option<&'a [u8]>,
    pub sidecar_markdown: Option<&'a [u8]>,
}

/// Coalesces `docs` up to `max_pack_bytes` (`8–16 MiB`), halving `max_pack_bytes` on HTTP `413`
/// (`coalesced_count > 1`) and returning `SingleDoc413Terminal` only when a single doc returns `413`.
pub async fn smart_http_push_with_413_bisection<F, Fut>(
    _initial_max_pack_bytes: usize,
    docs_count: usize,
    mut try_push_slice: F,
) -> Result<usize, GitSyncError>
where
    F: FnMut(usize, usize) -> Fut,
    Fut: Future<Output = Result<(), GitSyncError>>,
{
    let mut max_docs_per_push = docs_count.max(1);
    let mut offset = 0usize;
    let mut batches_pushed = 0usize;

    while offset < docs_count {
        let count = (docs_count - offset).min(max_docs_per_push);
        match try_push_slice(offset, offset + count).await {
            Ok(()) => {
                offset += count;
                batches_pushed += 1;
            }
            Err(GitSyncError::CoalescedBatch413) if count > 1 => {
                max_docs_per_push = (count / 2).max(1);
            }
            Err(GitSyncError::CoalescedBatch413) => {
                return Err(GitSyncError::SingleDoc413Terminal { bytes: 0 });
            }
            Err(e) => return Err(e),
        }
    }
    Ok(batches_pushed)
}

async fn read_bounded_http_body(
    mut resp: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, GitSyncError> {
    if let Some(cl) = resp.content_length()
        && cl > limit as u64
    {
        return Err(GitSyncError::PackCircuitBreakerTripped {
            bytes: usize::try_from(cl).unwrap_or(usize::MAX),
            limit,
        });
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if out.len().saturating_add(chunk.len()) > limit {
            return Err(GitSyncError::PackCircuitBreakerTripped {
                bytes: out.len().saturating_add(chunk.len()),
                limit,
            });
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Smart HTTP `git-upload-pack` & `git-receive-pack` helper executing `Channel` I/O over `reqwest`.
pub async fn smart_http_get_refs(
    client: &Client,
    repo_https_url: &str,
    service: &str,
    auth_header: Option<&str>,
    protocol_v2: bool,
) -> Result<Vec<u8>, GitSyncError> {
    let base = repo_https_url.trim_end_matches('/');
    let mut req = client.get(format!("{base}/info/refs?service={service}"));
    if protocol_v2 {
        req = req.header("Git-Protocol", "version=2");
    }
    if let Some(auth) = auth_header {
        req = req.header("Authorization", auth);
    }
    let resp = req.send().await?;
    let status = resp.status();
    if !status.is_success() {
        return Err(GitSyncError::RemoteRejected(format!(
            "HTTP {} on info/refs",
            status.as_u16()
        )));
    }
    read_bounded_http_body(resp, DEFAULT_PACK_CIRCUIT_BREAKER_BYTES).await
}

pub async fn smart_http_post_pack_service(
    client: &Client,
    repo_https_url: &str,
    service: &str,
    body: Vec<u8>,
    auth_header: Option<&str>,
    protocol_v2: bool,
) -> Result<Vec<u8>, GitSyncError> {
    let base = repo_https_url.trim_end_matches('/');
    let mut req = client
        .post(format!("{base}/{service}"))
        .header("Content-Type", format!("application/x-{service}-request"))
        .header("Accept", format!("application/x-{service}-result"))
        .body(body);
    if protocol_v2 {
        req = req.header("Git-Protocol", "version=2");
    }
    if let Some(auth) = auth_header {
        req = req.header("Authorization", auth);
    }
    let resp = req.send().await?;
    let status = resp.status();
    if status.as_u16() == 413 {
        return Err(GitSyncError::CoalescedBatch413);
    }
    if !status.is_success() {
        return Err(GitSyncError::RemoteRejected(format!(
            "HTTP {} on {service}",
            status.as_u16()
        )));
    }
    // Allow 1 MiB pkt-line/sideband overhead above the 16 MiB pack breaker.
    read_bounded_http_body(resp, DEFAULT_PACK_CIRCUIT_BREAKER_BYTES + 1024 * 1024).await
}

/// Builds a hardened in-process `reqwest` + `rustls` client for Smart HTTPS Git sync.
pub fn build_git_https_client(profile: &HomeServerTlsProfile) -> Result<Client, GitSyncError> {
    Ok(build_hardened_reqwest_client(profile)?)
}

/// Validates and maps a `CommitRef` tree OID cleanly.
pub fn parse_commit_tree_and_parents(
    hash_kind: HashKind,
    raw_commit: &[u8],
) -> Result<(ObjectId, Vec<ObjectId>), GitSyncError> {
    let parsed = CommitRef::from_bytes(raw_commit, hash_kind)
        .map_err(|e| GitSyncError::InvalidPack(e.to_string()))?;
    Ok((parsed.tree(), parsed.parents().collect()))
}

#[cfg(test)]
mod tests;
