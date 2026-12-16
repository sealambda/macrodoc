// SPDX-License-Identifier: MPL-2.0

//! Stateless Smart HTTP(S) Git + LFS outbox delivery runner with inline CAS rebase retries,
//! `.gitattributes`/`.lfsconfig` resolution, and fail-closed empty-tree protection.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use gix_hash::ObjectId;
use reqwest::Client;

use crate::sync_git::{
    BuiltGitCommit, CommitAuthorMeta, DEFAULT_PACK_CIRCUIT_BREAKER_BYTES, GitPackObjType,
    GitProtocolVersion, GitServerCapabilities, GitSpineCache, GitSyncError, LfsRepoRules,
    MAX_INLINE_CAS_REBASE_RETRIES, PendingGitFile, ReceivePackStatus, build_commit_packfile_v2,
    build_rebased_inbox_commit, encode_receive_pack_push_request, encode_upload_pack_fetch_request,
    encode_v2_ls_refs_request, extract_pack_from_upload_pack_response, find_root_lfs_config_oids,
    parse_commit_tree_and_parents, parse_inbound_pack_discarding_blobs,
    parse_receive_pack_discovery, parse_receive_pack_status, parse_upload_pack_discovery,
    parse_v2_ls_refs_response, smart_http_get_refs, smart_http_post_pack_service,
    try_compute_git_object_id, upload_object_lfs_batch_v1, validate_lfs_endpoint_for_auth,
};

use super::target_config::{JobDeliveryOutcome, SyncTargetConfig};
use super::{now_unix_ms, now_unix_secs};

/// Sanitizes `target_id` into a single safe directory name under `outbox_root/git_cache/`.
pub(super) fn sanitize_target_id_segment(target_id: &str) -> String {
    let clean: String = target_id
        .chars()
        .take(64)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if !clean.chars().any(|c| c.is_ascii_alphanumeric()) {
        "default".to_owned()
    } else {
        clean
    }
}

struct FetchedGitHeadState {
    capabilities: GitServerCapabilities,
    branch_oid: Option<ObjectId>,
    base_tree_oid: Option<ObjectId>,
    trees_map: HashMap<ObjectId, Vec<u8>>,
    config_blobs: HashMap<ObjectId, Vec<u8>>,
    initial_pack: Option<Vec<u8>>,
}

async fn fetch_git_head_state(
    http: &Client,
    cfg: &SyncTargetConfig,
    branch_ref: &str,
) -> Result<FetchedGitHeadState, GitSyncError> {
    let auth_hdr = cfg.auth_header.as_deref();
    let adv_upload =
        smart_http_get_refs(http, &cfg.repo_url, "git-upload-pack", auth_hdr, true).await?;
    let mut disc = parse_upload_pack_discovery(&adv_upload, branch_ref)?;
    if disc.capabilities.protocol == GitProtocolVersion::V2 {
        let ls_req = encode_v2_ls_refs_request(branch_ref)?;
        let ls_resp = smart_http_post_pack_service(
            http,
            &cfg.repo_url,
            "git-upload-pack",
            ls_req,
            auth_hdr,
            true,
        )
        .await?;
        disc.branch_oid = parse_v2_ls_refs_response(&ls_resp, branch_ref)?;
        disc.unborn_repo = disc.branch_oid.is_none();
    }

    let hash_kind = disc.capabilities.hash_kind;
    let mut trees_map = HashMap::new();
    let mut base_tree_oid = None;
    let mut config_blobs = HashMap::new();
    let mut initial_pack = None;
    if let Some(head_oid) = disc.branch_oid {
        let fetch_req =
            encode_upload_pack_fetch_request(&disc.capabilities, &[head_oid], None, false)?;
        let fetch_resp = smart_http_post_pack_service(
            http,
            &cfg.repo_url,
            "git-upload-pack",
            fetch_req,
            auth_hdr,
            disc.capabilities.protocol == GitProtocolVersion::V2,
        )
        .await?;
        let pack = extract_pack_from_upload_pack_response(&fetch_resp)?;
        let parsed = parse_inbound_pack_discarding_blobs(
            &pack,
            hash_kind,
            &HashSet::new(),
            DEFAULT_PACK_CIRCUIT_BREAKER_BYTES,
        )?;
        if let Some(raw_commit) = parsed.commits.get(&head_oid)
            && let Ok((t_oid, _)) = parse_commit_tree_and_parents(hash_kind, raw_commit)
        {
            base_tree_oid = Some(t_oid);
        }
        trees_map = parsed.trees;
        config_blobs = parsed.config_blobs;
        initial_pack = Some(pack);
    }
    if disc.branch_oid.is_some() && base_tree_oid.is_none() {
        return Err(missing_head_tree_error());
    }
    Ok(FetchedGitHeadState {
        capabilities: disc.capabilities,
        branch_oid: disc.branch_oid,
        base_tree_oid,
        trees_map,
        config_blobs,
        initial_pack,
    })
}

fn cache_and_absorb_config_blobs(
    found: HashMap<ObjectId, Vec<u8>>,
    wanted: &[(&'static str, ObjectId)],
    spine_cache: Option<&GitSpineCache>,
    missing_set: &mut HashSet<ObjectId>,
    config_blobs: &mut HashMap<ObjectId, Vec<u8>>,
) {
    for (oid, blob) in found {
        if let Some(&(rel, _)) = wanted.iter().find(|&&(_, o)| o == oid)
            && let Some(cache) = spine_cache
        {
            cache.put_config_blob(&oid, rel, &blob).ok();
        }
        missing_set.remove(&oid);
        config_blobs.insert(oid, blob);
    }
}

async fn resolve_git_lfs_content(
    http: &Client,
    cfg: &SyncTargetConfig,
    head: &mut FetchedGitHeadState,
    spine_cache: Option<&mut GitSpineCache>,
    deterministic_filename: &str,
    payload: &[u8],
) -> Result<Vec<u8>, GitSyncError> {
    let auth_hdr = cfg.auth_header.as_deref();
    let hash_kind = head.capabilities.hash_kind;
    let Some(root_oid) = head.base_tree_oid else {
        return if cfg.force_lfs {
            upload_object_lfs_batch_v1(http, cfg.lfs_url.as_deref(), auth_hdr, payload).await
        } else {
            Ok(payload.to_vec())
        };
    };
    let Some(root_bytes) = head.trees_map.get(&root_oid) else {
        return Ok(payload.to_vec());
    };
    let Ok((attr_oid, lfs_cfg_oid)) = find_root_lfs_config_oids(hash_kind, root_bytes) else {
        return Ok(payload.to_vec());
    };

    let mut wanted: Vec<(&'static str, ObjectId)> = Vec::new();
    if let Some(o) = attr_oid {
        wanted.push((".gitattributes", o));
    }
    if let Some(o) = lfs_cfg_oid {
        wanted.push((".lfsconfig", o));
    }
    let mut missing_set: HashSet<ObjectId> = HashSet::new();
    for &(_rel, oid) in &wanted {
        if head.config_blobs.contains_key(&oid) {
            continue;
        }
        if let Some(cached) = spine_cache
            .as_deref()
            .and_then(|c| c.get_config_blob(&oid).ok().flatten())
        {
            head.config_blobs.insert(oid, cached);
        } else {
            missing_set.insert(oid);
        }
    }
    if !missing_set.is_empty()
        && let Some(ref pack) = head.initial_pack
        && let Ok(reparsed) = parse_inbound_pack_discarding_blobs(
            pack,
            hash_kind,
            &missing_set,
            DEFAULT_PACK_CIRCUIT_BREAKER_BYTES,
        )
    {
        cache_and_absorb_config_blobs(
            reparsed.config_blobs,
            &wanted,
            spine_cache.as_deref(),
            &mut missing_set,
            &mut head.config_blobs,
        );
    }
    if !missing_set.is_empty() {
        let missing_oids: Vec<ObjectId> = missing_set.iter().copied().collect();
        if let Ok(cfg_req) =
            encode_upload_pack_fetch_request(&head.capabilities, &missing_oids, None, true)
            && let Ok(cfg_resp) = smart_http_post_pack_service(
                http,
                &cfg.repo_url,
                "git-upload-pack",
                cfg_req,
                auth_hdr,
                head.capabilities.protocol == GitProtocolVersion::V2,
            )
            .await
            && let Ok(cfg_pack) = extract_pack_from_upload_pack_response(&cfg_resp)
            && let Ok(parsed_cfg) = parse_inbound_pack_discarding_blobs(
                &cfg_pack,
                hash_kind,
                &missing_set,
                DEFAULT_PACK_CIRCUIT_BREAKER_BYTES,
            )
        {
            cache_and_absorb_config_blobs(
                parsed_cfg.config_blobs,
                &wanted,
                spine_cache.as_deref(),
                &mut missing_set,
                &mut head.config_blobs,
            );
        }
    }
    if !missing_set.is_empty() {
        return Err(GitSyncError::LfsFailClosed(
            "root tree contains .gitattributes/.lfsconfig whose blobs could not be fetched"
                .to_owned(),
        ));
    }

    let attr_str = attr_oid
        .and_then(|o| head.config_blobs.get(&o))
        .and_then(|b| std::str::from_utf8(b).ok());
    let lfs_str = lfs_cfg_oid
        .and_then(|o| head.config_blobs.get(&o))
        .and_then(|b| std::str::from_utf8(b).ok());
    let rules = LfsRepoRules::parse(attr_str, lfs_str);
    if !rules.requires_lfs_for_path(deterministic_filename, cfg.force_lfs) {
        return Ok(payload.to_vec());
    }
    let lfs_ep = cfg
        .lfs_url
        .as_deref()
        .or(rules.lfs_url_from_config.as_deref());
    if let Some(lfs_url) = lfs_ep {
        validate_lfs_endpoint_for_auth(&cfg.repo_url, lfs_url, cfg.lfs_url.as_deref())?;
    }
    upload_object_lfs_batch_v1(http, lfs_ep, auth_hdr, payload).await
}

async fn push_rebased_git_pack(
    http: &Client,
    cfg: &SyncTargetConfig,
    branch_ref: &str,
    head: &FetchedGitHeadState,
    built: &BuiltGitCommit,
    push_content: &[u8],
) -> Result<ReceivePackStatus, GitSyncError> {
    let auth_hdr = cfg.auth_header.as_deref();
    let hash_kind = head.capabilities.hash_kind;
    let pack = build_commit_packfile_v2(hash_kind, &[push_content], built)?;
    let adv_recv =
        smart_http_get_refs(http, &cfg.repo_url, "git-receive-pack", auth_hdr, false).await?;
    let (recv_caps, _) = parse_receive_pack_discovery(&adv_recv, branch_ref)?;
    let push_req = encode_receive_pack_push_request(
        &recv_caps,
        head.branch_oid,
        built.commit_oid,
        branch_ref,
        &pack,
    )?;
    let push_resp = smart_http_post_pack_service(
        http,
        &cfg.repo_url,
        "git-receive-pack",
        push_req,
        auth_hdr,
        false,
    )
    .await?;
    parse_receive_pack_status(&push_resp, branch_ref)
}

pub(super) async fn deliver_git_http_job(
    outbox_root: &Path,
    kek_outbox: &[u8; 32],
    cfg: &SyncTargetConfig,
    deterministic_filename: &str,
    payload: Vec<u8>,
) -> JobDeliveryOutcome {
    let http = match cfg.build_git_http_client(&cfg.repo_url) {
        Ok(c) => c,
        Err(e) => {
            return JobDeliveryOutcome::Terminal {
                code: "GIT_TLS_OR_SSRF_REJECTED",
                detail: e.to_string(),
            };
        }
    };
    let branch_ref = if cfg.branch_ref.is_empty() {
        "refs/heads/main"
    } else {
        cfg.branch_ref.as_str()
    };
    let cache_dir = outbox_root
        .join("git_cache")
        .join(sanitize_target_id_segment(&cfg.target_id));
    std::fs::create_dir_all(&cache_dir).ok();
    let mut spine_cache = GitSpineCache::open(&cache_dir.join("trees.sqlite"), kek_outbox).ok();

    for attempt in 0..MAX_INLINE_CAS_REBASE_RETRIES {
        let mut head = match fetch_git_head_state(&http, cfg, branch_ref).await {
            Ok(h) => h,
            Err(e) => return classify_git_error(e),
        };
        let hash_kind = head.capabilities.hash_kind;
        let push_content = match resolve_git_lfs_content(
            &http,
            cfg,
            &mut head,
            spine_cache.as_mut(),
            deterministic_filename,
            &payload,
        )
        .await
        {
            Ok(c) => c,
            Err(e) => return classify_git_error(e),
        };

        let blob_oid =
            match try_compute_git_object_id(hash_kind, GitPackObjType::Blob, &push_content) {
                Ok(o) => o,
                Err(e) => return classify_git_error(e),
            };
        let author = CommitAuthorMeta {
            author_name: &cfg.author_name,
            author_email: &cfg.author_email,
            timestamp_secs: now_unix_secs() + attempt as i64,
            message: "macrodoc: archive inbox scan",
        };
        let built = match build_rebased_inbox_commit(
            hash_kind,
            head.base_tree_oid,
            head.branch_oid,
            &head.trees_map,
            &[PendingGitFile {
                relpath: deterministic_filename.to_owned(),
                blob_oid,
                executable: false,
            }],
            &author,
        ) {
            Ok(b) => b,
            Err(e) => return classify_git_error(e),
        };

        match push_rebased_git_pack(&http, cfg, branch_ref, &head, &built, &push_content).await {
            Ok(ReceivePackStatus::Ok) => {
                if let Some(ref mut c) = spine_cache {
                    c.set_last_known_head(branch_ref, &built.commit_oid, now_unix_ms())
                        .ok();
                }
                return JobDeliveryOutcome::Succeeded {
                    remote_ref: format_git_remote_ref(&built.commit_oid),
                };
            }
            Ok(ReceivePackStatus::NonFastForwardOrRejected(msg)) => {
                if attempt + 1 < MAX_INLINE_CAS_REBASE_RETRIES {
                    continue;
                }
                return JobDeliveryOutcome::Deferred {
                    retry_after_secs: None,
                    code: "GIT_NON_FAST_FORWARD",
                    detail: msg,
                };
            }
            Err(e) => return classify_git_error(e),
        }
    }

    JobDeliveryOutcome::Deferred {
        retry_after_secs: None,
        code: "GIT_REBASE_EXHAUSTED",
        detail: "exhausted CAS rebase retries".to_owned(),
    }
}

/// The branch exists but its head commit could not be read from the fetched pack. Building a
/// commit now would start from an empty root tree and wipe the remote's files on push.
fn missing_head_tree_error() -> GitSyncError {
    GitSyncError::InvalidPack(
        "fetched pack does not contain the branch head commit; refusing to push an empty tree over it"
            .to_owned(),
    )
}

fn format_git_remote_ref(oid: &ObjectId) -> String {
    let hex = oid.to_hex().to_string();
    let short_len = hex.len().min(32);
    format!("git:{}", &hex[..short_len])
}

fn classify_git_error(err: GitSyncError) -> JobDeliveryOutcome {
    match err {
        GitSyncError::LfsFailClosed(m) => JobDeliveryOutcome::Terminal {
            code: "GIT_TERMINAL",
            detail: m,
        },
        GitSyncError::SingleDoc413Terminal { bytes } => JobDeliveryOutcome::Terminal {
            code: "GIT_413_TERMINAL",
            detail: format!("HTTP 413 for {bytes} B"),
        },
        GitSyncError::Http(e) => JobDeliveryOutcome::Deferred {
            retry_after_secs: None,
            code: "GIT_NETWORK",
            detail: e.to_string(),
        },
        other => JobDeliveryOutcome::Deferred {
            retry_after_secs: None,
            code: "GIT_RETRYABLE",
            detail: other.to_string(),
        },
    }
}

pub(super) fn reject_unsupported_git_transport(
    cfg: &SyncTargetConfig,
) -> Option<JobDeliveryOutcome> {
    if cfg.transport == "ssh"
        || (!cfg.repo_url.starts_with("http://") && !cfg.repo_url.starts_with("https://"))
    {
        Some(JobDeliveryOutcome::Terminal {
            code: "GIT_UNSUPPORTED_TRANSPORT",
            detail: "Git sync supports Smart HTTP(S) + LFS only".to_owned(),
        })
    } else {
        None
    }
}
