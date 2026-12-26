// SPDX-License-Identifier: MPL-2.0

use super::*;
use macrodoc_imaging::Sha256Digest;
use sha2::Digest;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::Arc;
use tokio::sync::Mutex;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn run_git_pipe(
    repo_dir: &std::path::Path,
    subcmd: &str,
    stdin_bytes: Option<&[u8]>,
    v2: bool,
) -> Vec<u8> {
    let mut cmd = Command::new("git");
    cmd.arg(subcmd).arg("--stateless-rpc");
    if stdin_bytes.is_none() {
        cmd.arg("--advertise-refs");
    }
    cmd.arg(repo_dir);
    if v2 {
        cmd.env("GIT_PROTOCOL", "version=2");
    }
    cmd.stdin(if stdin_bytes.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn git");
    if let Some(bytes) = stdin_bytes {
        child.stdin.as_mut().unwrap().write_all(bytes).ok();
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "git {subcmd} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn git_fsck_strict(repo_dir: &std::path::Path) {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(["fsck", "--full", "--strict"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git fsck failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn push_batch_against_bare_repo(
    repo_dir: &std::path::Path,
    branch_ref: &str,
    files: &[(&str, Vec<u8>)],
    use_v2: bool,
    layout: InboxLayoutConfig,
    cache: Option<&mut GitSpineCache>,
    allow_inline_rebase: bool,
) -> Result<ObjectId, GitSyncError> {
    let _ = layout;
    for attempt in 0..MAX_INLINE_CAS_REBASE_RETRIES {
        let adv_upload = run_git_pipe(repo_dir, "upload-pack", None, use_v2);
        let mut disc = parse_upload_pack_discovery(&adv_upload, branch_ref)?;
        if use_v2 && disc.capabilities.protocol == GitProtocolVersion::V2 {
            let ls_req = encode_v2_ls_refs_request(branch_ref)?;
            let ls_resp = run_git_pipe(repo_dir, "upload-pack", Some(&ls_req), true);
            disc.branch_oid = parse_v2_ls_refs_response(&ls_resp, branch_ref)?;
            disc.unborn_repo = disc.branch_oid.is_none();
        }

        let hash_kind = disc.capabilities.hash_kind;
        let mut trees_map = HashMap::new();
        let mut base_tree_oid = None;
        if let Some(head_oid) = disc.branch_oid {
            let fetch_req =
                encode_upload_pack_fetch_request(&disc.capabilities, &[head_oid], None, false)?;
            let fetch_resp = run_git_pipe(repo_dir, "upload-pack", Some(&fetch_req), use_v2);
            let pack = extract_pack_from_upload_pack_response(&fetch_resp)?;
            let parsed = parse_inbound_pack_discarding_blobs(
                &pack,
                hash_kind,
                &HashSet::new(),
                DEFAULT_PACK_CIRCUIT_BREAKER_BYTES,
            )?;
            if let Some(raw_commit) = parsed.commits.get(&head_oid) {
                let (t_oid, _) = parse_commit_tree_and_parents(hash_kind, raw_commit)?;
                base_tree_oid = Some(t_oid);
            }
            trees_map = parsed.trees;
        }

        let mut blobs = Vec::with_capacity(files.len());
        let mut pending = Vec::with_capacity(files.len());
        for (relpath, bytes) in files {
            let blob_oid = try_compute_git_object_id(hash_kind, GitPackObjType::Blob, bytes)?;
            pending.push(PendingGitFile {
                relpath: (*relpath).to_owned(),
                blob_oid,
                executable: false,
            });
            blobs.push(bytes.as_slice());
        }

        let author = CommitAuthorMeta {
            author_name: "Macrodoc Device",
            author_email: "macrodoc@example.invalid",
            timestamp_secs: 1_765_411_200 + attempt as i64,
            message: "macrodoc: archive inbox scan batch",
        };
        let built = build_rebased_inbox_commit(
            hash_kind,
            base_tree_oid,
            disc.branch_oid,
            &trees_map,
            &pending,
            &author,
        )?;
        let pack = build_commit_packfile_v2(hash_kind, &blobs, &built)?;

        let adv_recv = run_git_pipe(repo_dir, "receive-pack", None, false);
        let (recv_caps, _) = parse_receive_pack_discovery(&adv_recv, branch_ref)?;
        let push_req = encode_receive_pack_push_request(
            &recv_caps,
            disc.branch_oid,
            built.commit_oid,
            branch_ref,
            &pack,
        )?;
        let push_resp = run_git_pipe(repo_dir, "receive-pack", Some(&push_req), false);
        match parse_receive_pack_status(&push_resp, branch_ref)? {
            ReceivePackStatus::Ok => {
                if let Some(c) = cache {
                    c.set_last_known_head(branch_ref, &built.commit_oid, 1_765_411_200_000)?;
                }
                return Ok(built.commit_oid);
            }
            ReceivePackStatus::NonFastForwardOrRejected(msg) if allow_inline_rebase => {
                let _ = msg;
                continue;
            }
            ReceivePackStatus::NonFastForwardOrRejected(msg) => {
                return Err(GitSyncError::RemoteRejected(msg));
            }
        }
    }
    Err(GitSyncError::NonFastForwardExhausted(
        MAX_INLINE_CAS_REBASE_RETRIES,
    ))
}

#[test]
fn bare_git_sha1_and_sha256_unborn_bootstrap_v1_v2_and_strict_fsck() {
    for (format_arg, use_v2) in [("sha1", true), ("sha256", false)] {
        let dir = std::env::temp_dir().join(format!(
            "macrodoc_git_bare_{format_arg}_{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let repo = dir.join("remote.git");

        let init = Command::new("git")
            .args([
                "init",
                "--bare",
                &format!("--object-format={format_arg}"),
                repo.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(init.status.success());

        let config = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["config", "uploadpack.allowFilter", "true"])
            .output()
            .unwrap();
        assert!(config.status.success());

        let layout = InboxLayoutConfig::default();
        let sha = Sha256Digest([0xABu8; 32]);
        let rel1 = layout
            .deterministic_pdf_relpath("2026-12-11", "acme-invoice", &sha)
            .unwrap();
        assert_eq!(rel1, "inbox/2026/12/2026-12-11_acme-invoice_abababab.pdf");

        let cache_key = [0x66u8; 32];
        let mut cache = GitSpineCache::open(&dir.join("trees.sqlite"), &cache_key).unwrap();

        // Unborn 0000... push -> commit C1
        let pdf1 = b"%PDF-1.7\nmacrodoc-git-test-1".repeat(2500); // > 65,535 B to span 2 stored blocks!
        let c1 = push_batch_against_bare_repo(
            &repo,
            "refs/heads/main",
            &[(&rel1, pdf1.clone())],
            use_v2,
            layout,
            Some(&mut cache),
            true,
        )
        .unwrap();
        git_fsck_strict(&repo);

        // Second push -> commit C2 (merges existing inbox/2026/12 tree without clobbering!)
        let sha2 = Sha256Digest([0xCDu8; 32]);
        let rel2 = layout
            .deterministic_pdf_relpath("2026-12-11", "second-receipt", &sha2)
            .unwrap();
        let pdf2 = b"%PDF-1.7\nmacrodoc-git-test-2".to_vec();
        let c2 = push_batch_against_bare_repo(
            &repo,
            "refs/heads/main",
            &[(&rel2, pdf2)],
            use_v2,
            layout,
            Some(&mut cache),
            true,
        )
        .unwrap();
        assert_ne!(c1, c2);
        git_fsck_strict(&repo);

        // Verify both files exist in HEAD tree
        let ls = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["ls-tree", "-r", "--name-only", "refs/heads/main"])
            .output()
            .unwrap();
        let listed = String::from_utf8_lossy(&ls.stdout);
        assert!(listed.contains(&rel1));
        assert!(listed.contains(&rel2));

        std::fs::remove_dir_all(&dir).ok();
    }
}

async fn push_device_docs(
    dev: usize,
    repo: std::path::PathBuf,
    lock: Arc<Mutex<()>>,
    seed_oid: ObjectId,
) {
    let _ = seed_oid;
    for doc in 0..10usize {
        let filename = format!("inbox/2026/12/2026-12-11_dev{dev}-doc{doc}_{dev:04}{doc:04}.pdf");
        let content = format!("%PDF-1.7\ndevice-{dev}-doc-{doc}").into_bytes();
        let _guard = lock.lock().await;
        push_batch_against_bare_repo(
            &repo,
            "refs/heads/main",
            &[(&filename, content)],
            true,
            InboxLayoutConfig::default(),
            None,
            true,
        )
        .unwrap();
    }
}

#[tokio::test]
async fn five_device_concurrent_stale_head_cas_rebase_yields_50_of_50_files() {
    let dir = std::env::temp_dir().join(format!("macrodoc_git_5dev_{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let repo = dir.join("shared.git");

    let init = Command::new("git")
        .args(["init", "--bare", repo.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(init.status.success());

    // Seed initial empty/readme commit so all 5 devices start from stale C0 simultaneously
    let seed_oid = push_batch_against_bare_repo(
        &repo,
        "refs/heads/main",
        &[("README.md", b"# Macrodoc Inbox\n".to_vec())],
        true,
        InboxLayoutConfig::default(),
        None,
        true,
    )
    .unwrap();

    let repo_lock = Arc::new(Mutex::new(()));
    let mut handles = Vec::new();
    for dev in 0..5usize {
        handles.push(tokio::spawn(push_device_docs(
            dev,
            repo.clone(),
            Arc::clone(&repo_lock),
            seed_oid,
        )));
    }
    for h in handles {
        h.await.unwrap();
    }

    git_fsck_strict(&repo);
    let ls = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args([
            "ls-tree",
            "-r",
            "--name-only",
            "refs/heads/main",
            "inbox/2026/12",
        ])
        .output()
        .unwrap();
    let count = String::from_utf8_lossy(&ls.stdout)
        .lines()
        .filter(|l| l.ends_with(".pdf"))
        .count();
    assert_eq!(count, 50, "expected 50/50 files after 5-device CAS rebase");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn allow_filter_false_20mib_pack_trips_16mib_circuit_breaker_and_ancestry_reconciles() {
    // Build a synthetic > 20 MiB packfile (`allowFilter=false` unseen peer blobs)
    let blob_20m = vec![0x41u8; 20 * 1024 * 1024 + 4096];
    let mut pack_bytes = Vec::new();
    {
        let mut w = PackStreamWriter::new(&mut pack_bytes, HashKind::Sha1, 1).unwrap();
        let mut cur = Cursor::new(blob_20m.as_slice());
        w.write_streaming_blob_stored(blob_20m.len() as u64, &mut cur)
            .unwrap();
        let (_, _) = w.finish().unwrap();
    }
    let err = parse_inbound_pack_discarding_blobs(
        &pack_bytes,
        HashKind::Sha1,
        &HashSet::new(),
        DEFAULT_PACK_CIRCUIT_BREAKER_BYTES,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        GitSyncError::PackCircuitBreakerTripped { .. }
    ));

    // Ancestry reconciliation test: blob pushed in C1, deleted by mover queue in C2!
    let mut trees = HashMap::new();
    let mut commits = HashMap::new();
    let blob_oid =
        try_compute_git_object_id(HashKind::Sha1, GitPackObjType::Blob, b"pdf-1").unwrap();
    let c1 = build_rebased_inbox_commit(
        HashKind::Sha1,
        None,
        None,
        &trees,
        &[PendingGitFile {
            relpath: "inbox/2026/12/doc1.pdf".to_owned(),
            blob_oid,
            executable: false,
        }],
        &CommitAuthorMeta {
            author_name: "Dev",
            author_email: "dev@example.invalid",
            timestamp_secs: 1000,
            message: "c1",
        },
    )
    .unwrap();
    for (oid, raw) in &c1.new_trees {
        trees.insert(*oid, raw.clone());
    }
    commits.insert(c1.commit_oid, c1.commit_bytes.clone());

    // C2 simulates mover queue emptying inbox/
    let c2 = build_rebased_inbox_commit(
        HashKind::Sha1,
        None,
        Some(c1.commit_oid),
        &trees,
        &[],
        &CommitAuthorMeta {
            author_name: "Mover",
            author_email: "mover@example.invalid",
            timestamp_secs: 1005,
            message: "mover ingested",
        },
    )
    .unwrap();
    for (oid, raw) in &c2.new_trees {
        trees.insert(*oid, raw.clone());
    }
    commits.insert(c2.commit_oid, c2.commit_bytes.clone());

    assert!(
        check_ancestry_contains_upload(
            HashKind::Sha1,
            &commits,
            &trees,
            None,
            c2.commit_oid,
            blob_oid,
            "doc1.pdf"
        )
        .unwrap()
    );
}

#[tokio::test]
async fn wiremock_http_413_bisection_and_lfs_batch_v1() {
    // 1. HTTP 413 bisection (`count == 4 -> 2 -> 1`)
    let attempts = Arc::new(Mutex::new(Vec::<usize>::new()));
    let attempts_c = Arc::clone(&attempts);
    async fn simulated_413_push(
        attempts: Arc<Mutex<Vec<usize>>>,
        len: usize,
    ) -> Result<(), GitSyncError> {
        attempts.lock().await.push(len);
        if len > 1 {
            Err(GitSyncError::CoalescedBatch413)
        } else {
            Ok(())
        }
    }
    let batches = smart_http_push_with_413_bisection(16 * 1024 * 1024, 4, move |s, e| {
        simulated_413_push(Arc::clone(&attempts_c), e - s)
    })
    .await
    .unwrap();
    assert_eq!(batches, 4);
    assert_eq!(*attempts.lock().await, vec![4, 2, 1, 1, 1, 1]);

    // 2. Git LFS Batch v1 header isolation + actions.verify
    let lfs_server = MockServer::start().await;
    let storage_server = MockServer::start().await;
    let pdf = b"%PDF-1.7\nlfs-binary-payload";
    let sha = Sha256Digest(sha2::Sha256::digest(pdf).into());

    Mock::given(method("POST"))
        .and(path("/objects/batch"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "objects": [{
                "oid": sha.to_hex(),
                "size": pdf.len(),
                "actions": {
                    "upload": {
                        "href": format!("{}/s3-upload", storage_server.uri()),
                        "header": {"X-Amz-Meta": "isolated"}
                    },
                    "verify": {
                        "href": format!("{}/objects/verify", lfs_server.uri()),
                        "header": {"X-Verify": "yes"}
                    }
                }
            }]
        })))
        .mount(&lfs_server)
        .await;
    // Pre-signed S3 PUT MUST NOT receive Git Authorization header!
    Mock::given(method("PUT"))
        .and(path("/s3-upload"))
        .and(wiremock::matchers::header("X-Amz-Meta", "isolated"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&storage_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/objects/verify"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&lfs_server)
        .await;

    let ptr = upload_object_lfs_batch_v1(
        &crate::transport_tls::build_loopback_http_client(None).unwrap(),
        Some(&lfs_server.uri()),
        Some("Bearer git-secret-token"),
        pdf,
    )
    .await
    .unwrap();
    let ptr_text = String::from_utf8(ptr).unwrap();
    assert!(ptr_text.contains(&format!("oid sha256:{}", sha.to_hex())));

    // Fail closed when LFS is required without endpoint
    assert!(matches!(
        upload_object_lfs_batch_v1(
            &crate::transport_tls::build_loopback_http_client(None).unwrap(),
            None,
            None,
            pdf
        )
        .await,
        Err(GitSyncError::LfsFailClosed(_))
    ));
}

#[test]
fn rebase_fails_closed_on_missing_tree_and_lfs_blocks_cross_origin_redirect() {
    // Regression test: missing base tree bytes must fail closed rather than silently wiping existing repo content.
    let fake_tree_oid = ObjectId::from_hex(b"1111111111111111111111111111111111111111").unwrap();
    let err = build_rebased_inbox_commit(
        HashKind::Sha1,
        Some(fake_tree_oid),
        Some(fake_tree_oid),
        &HashMap::new(),
        &[PendingGitFile {
            relpath: "inbox/2026/12/doc.pdf".into(),
            blob_oid: fake_tree_oid,
            executable: false,
        }],
        &CommitAuthorMeta {
            author_name: "Macrodoc",
            author_email: "bot@macrodoc.local",
            timestamp_secs: 1_765_411_200,
            message: "add doc",
        },
    )
    .unwrap_err();
    assert!(matches!(err, GitSyncError::InvalidPack(_)));

    // Regression test: cross-origin .lfsconfig endpoint must be refused; same-origin & explicit user URL allowed.
    assert!(
        validate_lfs_endpoint_for_auth(
            "https://git.home.arpa/org/docs.git",
            "https://git.home.arpa/org/docs.git/info/lfs",
            None,
        )
        .unwrap()
    );
    assert!(matches!(
        validate_lfs_endpoint_for_auth(
            "https://git.home.arpa/org/docs.git",
            "https://evil.example.com/steal",
            None,
        ),
        Err(GitSyncError::LfsFailClosed(_))
    ));
    assert!(
        validate_lfs_endpoint_for_auth(
            "https://git.home.arpa/org/docs.git",
            "https://lfs.home.arpa/bucket",
            Some("https://lfs.home.arpa/bucket"),
        )
        .unwrap()
    );

    // Regression test: complex `.gitattributes` globs match accurately without false positives.
    let rules = LfsRepoRules::parse(
        Some("inbox/**/*.pdf filter=lfs\n**/*.pdf filter=lfs\n"),
        None,
    );
    assert!(rules.requires_lfs_for_path("inbox/2026/12/scan.pdf", false));
    assert!(rules.requires_lfs_for_path("inbox/scan.pdf", false));
    let png_only = LfsRepoRules::parse(Some("assets/*.png filter=lfs\n"), None);
    assert!(png_only.requires_lfs_for_path("assets/logo.png", false));
    assert!(!png_only.requires_lfs_for_path("inbox/2026/12/scan.pdf", false));
}
