// SPDX-License-Identifier: MPL-2.0

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use macrodoc_imaging::Sha256Digest;
use sha2::{Digest, Sha256};
use tar::EntryType;

use super::*;

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = next_staging_seq();
    std::env::temp_dir().join(format!(
        "macrodoc_ml_{label}_{}_{nanos}_{seq}",
        std::process::id()
    ))
}

fn build_tar_zst(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut tar_buf = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_buf);
        for (name, content) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, name, *content).unwrap();
        }
        builder.finish().unwrap();
    }
    zstd::stream::encode_all(io::Cursor::new(&tar_buf), 3).unwrap()
}

fn count_entries_recursive(dir: &Path) -> usize {
    if !dir.exists() {
        return 0;
    }
    let mut count = 0usize;
    for e in fs::read_dir(dir).unwrap() {
        let e = e.unwrap();
        count += 1;
        if e.file_type().unwrap().is_dir() {
            count += count_entries_recursive(&e.path());
        }
    }
    count
}

#[test]
fn minisign_and_ed25519_signed_pack_installs_atomically_and_tamper_leaves_zero_files() {
    let root = unique_temp_dir("install_ok_and_tamper");
    let signer = PackSigningKey::from_seed_bytes([0x42u8; 32]);
    let key_id = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
    let pubkey_str = signer.export_minisign_pubkey(key_id, "macrodoc release key");
    let vk = PackVerifyingKey::from_minisign_pubkey(&pubkey_str).unwrap();

    let onnx_det = b"ONNX-DET-BINARY-PAYLOAD-v5";
    let onnx_rec = b"ONNX-REC-BINARY-PAYLOAD-v5";
    let archive = build_tar_zst(&[
        ("ppocrv5_mobile_det.onnx", onnx_det),
        ("ppocrv5_mobile_rec.onnx", onnx_rec),
    ]);
    let sha = Sha256Digest(Sha256::digest(&archive).into());
    let det_sha = Sha256Digest(Sha256::digest(onnx_det).into());
    let rec_sha = Sha256Digest(Sha256::digest(onnx_rec).into());

    let sig = signer.sign_minisign(
        key_id,
        &archive,
        "signature from macrodoc build",
        "timestamp:1765411200\tfile:ppocrv5-base.tar.zst",
    );

    let desc = PackInstallDescriptor {
        pack: ModelPackKind::PpOcrV5Base,
        expected_sha256: sha,
        signature: sig.clone(),
        expected_files: vec![
            ExpectedPackFile {
                relpath: "ppocrv5_mobile_det.onnx".into(),
                sha256: det_sha,
            },
            ExpectedPackFile {
                relpath: "ppocrv5_mobile_rec.onnx".into(),
                sha256: rec_sha,
            },
        ],
        max_uncompressed_bytes: DEFAULT_MAX_PACK_UNCOMPRESSED_BYTES,
    };

    // 1. 1-byte tamper in `.tar.zst` (representing altered .onnx/.gguf payload) MUST fail closed with 0 files on disk!
    let mut tampered = archive.clone();
    let mid = tampered.len() / 2;
    tampered[mid] ^= 0x01;
    let err = install_pack_from_tar_zst_bytes(&root, &desc, &vk, &tampered).unwrap_err();
    assert!(matches!(err, ModelPackError::Sha256Mismatch { .. }));
    assert_eq!(
        count_entries_recursive(&root),
        0,
        "tampered pack must leave ZERO partial files on disk"
    );

    // 2. Tamper inside `.onnx` with matching outer SHA-256 (invalid minisign signature!) -> fails closed with 0 files!
    let mut tampered_onnx = onnx_det.to_vec();
    tampered_onnx[0] ^= 0x01;
    let recompressed = build_tar_zst(&[
        ("ppocrv5_mobile_det.onnx", &tampered_onnx),
        ("ppocrv5_mobile_rec.onnx", onnx_rec),
    ]);
    let mut desc_rehash = desc.clone();
    desc_rehash.expected_sha256 = Sha256Digest(Sha256::digest(&recompressed).into());
    let err_sig =
        install_pack_from_tar_zst_bytes(&root, &desc_rehash, &vk, &recompressed).unwrap_err();
    assert!(matches!(
        err_sig,
        ModelPackError::SignatureVerificationFailed
    ));
    assert_eq!(count_entries_recursive(&root), 0);

    // 3. Wrong Ed25519 key -> fails closed with 0 files!
    let wrong_vk = PackSigningKey::from_seed_bytes([0x99u8; 32]).verifying_key(Some(key_id));
    let err_key = install_pack_from_tar_zst_bytes(&root, &desc, &wrong_vk, &archive).unwrap_err();
    assert!(matches!(
        err_key,
        ModelPackError::SignatureVerificationFailed
    ));
    assert_eq!(count_entries_recursive(&root), 0);

    // 4. Valid minisign archive installs cleanly and atomically via `.tar.zst` file import too!
    let tar_file = unique_temp_dir("archive_file").with_extension("tar.zst");
    fs::write(&tar_file, &archive).unwrap();
    let rec = install_pack_from_tar_zst_file(&root, &desc, &vk, &tar_file).unwrap();
    fs::remove_file(&tar_file).ok();

    assert_eq!(rec.pack_id, "ppocrv5-base");
    assert_eq!(rec.files.len(), 2);
    assert!(root.join("ppocrv5-base/ppocrv5_mobile_det.onnx").exists());
    assert!(root.join("ppocrv5-base/pack.installed.json").exists());

    let installed = list_installed_packs(&root).unwrap();
    assert_eq!(installed.len(), 1);
    assert_eq!(installed[0].archive_sha256, sha);

    // Verify SHA-256 runtime check passes on untouched pack and fails closed on post-install tamper
    let det_path = resolve_verified_model_file(
        &root,
        Some(&ModelPackKind::PpOcrV5Base),
        "ppocrv5_mobile_det.onnx",
        Some(&det_sha),
    )
    .unwrap();
    assert!(det_path.is_file());
    let mut altered = fs::read(&det_path).unwrap();
    altered[0] ^= 0xFF;
    fs::write(&det_path, &altered).unwrap();
    let tamper_err = resolve_verified_model_file(
        &root,
        Some(&ModelPackKind::PpOcrV5Base),
        "ppocrv5_mobile_det.onnx",
        Some(&det_sha),
    )
    .unwrap_err();
    assert!(matches!(tamper_err, ModelPackError::Sha256Mismatch { .. }));

    // Missing pack returns explicit ModelPackNotInstalled
    let missing_err = verify_installed_pack(&root, &ModelPackKind::CoreCvCleanRoom).unwrap_err();
    assert!(matches!(
        missing_err,
        ModelPackError::ModelPackNotInstalled(_)
    ));

    assert!(remove_installed_pack(&root, "ppocrv5-base").unwrap());
    fs::remove_dir_all(&root).ok();
}

#[test]
fn rejects_path_traversal_absolute_and_symlink_entries_with_zero_disk_residues() {
    let root = unique_temp_dir("traversal_reject");
    let signer = PackSigningKey::from_seed_bytes([0x07u8; 32]);
    let vk = signer.verifying_key(None);

    // Construct raw GNU tar bytes containing `../escape.gguf` and `/etc/passwd` (since tar::Builder blocks `..` itself)
    for bad_path in ["../escape.gguf", "/abs/model.onnx", "sub/../../evil.onnx"] {
        let mut tar_buf = Vec::new();
        let mut header = tar::Header::new_gnu();
        let data = b"BAD";
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        // Write raw path directly into GNU header name field (bytes 0..100) + recompute checksum
        let raw_hdr = header.as_mut_bytes();
        let path_bytes = bad_path.as_bytes();
        raw_hdr[..path_bytes.len()].copy_from_slice(path_bytes);
        header.set_cksum();

        tar_buf.extend_from_slice(header.as_bytes());
        let mut padded = [0u8; 512];
        padded[..data.len()].copy_from_slice(data);
        tar_buf.extend_from_slice(&padded);
        tar_buf.extend_from_slice(&[0u8; 1024]); // tar EOF

        let zst = zstd::stream::encode_all(io::Cursor::new(&tar_buf), 1).unwrap();
        let desc = PackInstallDescriptor {
            pack: ModelPackKind::PpOcrV5Base,
            expected_sha256: Sha256Digest(Sha256::digest(&zst).into()),
            signature: signer.sign_ed25519_raw(&zst),
            expected_files: vec![],
            max_uncompressed_bytes: DEFAULT_MAX_PACK_UNCOMPRESSED_BYTES,
        };

        let err = install_pack_from_tar_zst_bytes(&root, &desc, &vk, &zst).unwrap_err();
        assert!(
            matches!(err, ModelPackError::UnsafeTarEntry(_)),
            "expected UnsafeTarEntry for {bad_path}, got {err:?}"
        );
        // Only empty `root` may exist from create_dir_all; zero staging or partial files inside!
        assert_eq!(count_entries_recursive(&root), 0);
    }

    // Also reject symlink entries inside tarballs
    let mut tar_sym = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_sym);
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        builder
            .append_link(&mut header, "link.onnx", "/etc/passwd")
            .unwrap();
        builder.finish().unwrap();
    }
    let zst_sym = zstd::stream::encode_all(io::Cursor::new(&tar_sym), 1).unwrap();
    let desc_sym = PackInstallDescriptor {
        pack: ModelPackKind::PpOcrV5Base,
        expected_sha256: Sha256Digest(Sha256::digest(&zst_sym).into()),
        signature: signer.sign_ed25519_raw(&zst_sym),
        expected_files: vec![],
        max_uncompressed_bytes: DEFAULT_MAX_PACK_UNCOMPRESSED_BYTES,
    };
    let err_sym = install_pack_from_tar_zst_bytes(&root, &desc_sym, &vk, &zst_sym).unwrap_err();
    assert!(matches!(err_sym, ModelPackError::UnsafeTarEntry(_)));
    assert_eq!(count_entries_recursive(&root), 0);

    fs::remove_dir_all(&root).ok();
}

#[test]
fn lan_mirror_descriptor_and_catalog_enforces_osi_and_url_safety() {
    let catalog = built_in_pack_catalog();
    assert!(
        catalog
            .iter()
            .any(|c| c.pack == ModelPackKind::CoreCvCleanRoom && c.pack_id == "core-cv")
    );
    assert_eq!(
        OnnxModelKind::MobileNetV4DocSeg320.pack_kind(),
        Some(ModelPackKind::CoreCvCleanRoom)
    );
    assert_eq!(
        OnnxModelKind::UvDocCrease65x45.pack_kind(),
        Some(ModelPackKind::CoreCvCleanRoom)
    );
    assert!(
        catalog
            .iter()
            .any(|c| c.pack == ModelPackKind::CoreCvCleanRoom)
    );
    assert!(catalog.iter().any(|c| c.pack == ModelPackKind::PpOcrV5Base));

    let mirror = LanMirrorDescriptor {
        mirror_base_url: "https://nas.local:8443/macrodoc/models/".into(),
        archive_relpath: "packs/ppocrv5-base.tar.zst".into(),
        manifest_relpath: None,
        pack: ModelPackKind::PpOcrV5Base,
        expected_sha256: Sha256Digest([0xAA; 32]),
        archive_bytes: 0,
        signature: PackSignature::Ed25519Raw {
            signature_hex: "00".repeat(64),
        },
        expected_files: vec![],
        max_uncompressed_bytes: DEFAULT_MAX_PACK_UNCOMPRESSED_BYTES,
    };
    assert_eq!(
        mirror.resolved_archive_url().unwrap(),
        "https://nas.local:8443/macrodoc/models/packs/ppocrv5-base.tar.zst"
    );
    assert_eq!(
        mirror.resolved_manifest_url().unwrap(),
        "https://nas.local:8443/macrodoc/models/packs/ppocrv5-base.manifest.json"
    );

    let mut bad_mirror = mirror.clone();
    bad_mirror.mirror_base_url = "file:///etc/passwd".into();
    assert!(bad_mirror.resolved_archive_url().is_err());

    let mut bad_rel = mirror;
    bad_rel.archive_relpath = "../secrets.tar.zst".into();
    assert!(bad_rel.resolved_archive_url().is_err());

    assert!(validate_pack_id_clean("surya-ocr", "datalab-to/surya").is_err());
    assert!(validate_pack_id_clean("qwen2.5-3b", "Qwen/Qwen2.5-3B").is_err());
}

#[test]
fn minisign_sha256_streaming_install_and_core_cv_sha256_fallback() {
    let root = unique_temp_dir("minisign_sha256_stream");
    let signer = PackSigningKey::from_seed_bytes([0x55u8; 32]);
    let key_id = [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF, 0x01, 0x02];
    let pubkey_str = signer.export_minisign_pubkey(key_id, "macrodoc stream key");
    let vk = PackVerifyingKey::from_minisign_pubkey(&pubkey_str).unwrap();

    let docseg_bytes = b"ONNX-DOCSEG-320-MOCK";
    let uvdoc_bytes = b"ONNX-UVDOC-65X45-MOCK";
    let archive = build_tar_zst(&[
        ("mobilenetv4_docseg_320.onnx", docseg_bytes),
        ("uvdoc_crease_65x45.onnx", uvdoc_bytes),
    ]);
    let sha = Sha256Digest(Sha256::digest(&archive).into());
    let docseg_sha = Sha256Digest(Sha256::digest(docseg_bytes).into());
    let uvdoc_sha = Sha256Digest(Sha256::digest(uvdoc_bytes).into());
    let sig = signer.sign_minisign_sha256(
        key_id,
        &sha,
        "streamed sha256 sig",
        "pack=core-cv spdx=Apache-2.0",
    );

    let desc = PackInstallDescriptor {
        pack: ModelPackKind::CoreCvCleanRoom,
        expected_sha256: sha,
        signature: sig,
        expected_files: vec![
            ExpectedPackFile {
                relpath: "mobilenetv4_docseg_320.onnx".into(),
                sha256: docseg_sha,
            },
            ExpectedPackFile {
                relpath: "uvdoc_crease_65x45.onnx".into(),
                sha256: uvdoc_sha,
            },
        ],
        max_uncompressed_bytes: DEFAULT_MAX_PACK_UNCOMPRESSED_BYTES,
    };

    let archive_file = unique_temp_dir("core_cv_stream").with_extension("tar.zst");
    fs::write(&archive_file, &archive).unwrap();

    // Corrupt signature fails before extraction with zero residues.
    let mut bad_desc = desc.clone();
    bad_desc.signature =
        signer.sign_minisign_sha256(key_id, &Sha256Digest([0x99; 32]), "bad sig", "pack=core-cv");
    let sig_err = install_pack_from_tar_zst_file(&root, &bad_desc, &vk, &archive_file).unwrap_err();
    assert!(matches!(
        sig_err,
        ModelPackError::SignatureVerificationFailed
    ));
    assert_eq!(count_entries_recursive(&root), 0);

    // Corrupt SHA-256 fails before extraction with zero residues.
    let mut bad_sha_desc = desc.clone();
    bad_sha_desc.expected_sha256 = Sha256Digest([0x11; 32]);
    let sha_err =
        install_pack_from_tar_zst_file(&root, &bad_sha_desc, &vk, &archive_file).unwrap_err();
    assert!(matches!(sha_err, ModelPackError::Sha256Mismatch { .. }));
    assert_eq!(count_entries_recursive(&root), 0);

    // Valid streaming MinisignSha256 install succeeds.
    let rec = install_pack_from_tar_zst_file(&root, &desc, &vk, &archive_file).unwrap();
    fs::remove_file(&archive_file).ok();
    assert_eq!(rec.pack_id, "core-cv");
    assert_eq!(rec.files.len(), 2);
    let resolved_docseg = resolve_verified_model_file(
        &root,
        Some(&ModelPackKind::CoreCvCleanRoom),
        "mobilenetv4_docseg_320.onnx",
        None,
    )
    .unwrap();
    assert!(resolved_docseg.is_file());

    // Fallback to `core-cv/core-cv-models.sha256` when `pack.installed.json` is absent.
    fs::remove_file(root.join("core-cv/pack.installed.json")).unwrap();
    fs::write(
        root.join("core-cv/core-cv-models.sha256"),
        format!(
            "{}  mobilenetv4_docseg_320.onnx\n{}  uvdoc_crease_65x45.onnx\n",
            docseg_sha.to_hex(),
            uvdoc_sha.to_hex()
        ),
    )
    .unwrap();
    let fallback_path = resolve_verified_model_file(
        &root,
        Some(&ModelPackKind::CoreCvCleanRoom),
        "uvdoc_crease_65x45.onnx",
        None,
    )
    .unwrap();
    assert!(fallback_path.is_file());

    fs::remove_dir_all(&root).ok();
}

#[test]
fn parse_pairing_uri_accepts_rfc1918_and_loopback_rejects_public_and_bad_pubkeys() {
    let signer = PackSigningKey::from_seed_bytes([0x31u8; 32]);
    let pub_text = signer.export_minisign_pubkey(*b"MDOCPK01", "test");
    let pub_b64 = pub_text.lines().nth(1).unwrap();
    let pub_enc = pub_b64
        .replace('+', "%2B")
        .replace('/', "%2F")
        .replace('=', "%3D");

    for valid_host in [
        "http://127.0.0.1:18765",
        "http://localhost:18765",
        "http://192.168.1.42:18765",
        "http://10.0.0.5:8080",
        "http://172.16.12.3:18765",
        "https://192.168.1.42:8443",
    ] {
        let uri = format!("macrodoc-packs://{valid_host}/catalog.json?pubkey={pub_enc}");
        let info = parse_pairing_uri(&uri).unwrap_or_else(|e| panic!("{uri}: {e}"));
        assert_eq!(info.catalog_url, format!("{valid_host}/catalog.json"));
        assert_eq!(info.pubkey_minisign, pub_b64);
    }

    // Reject public plaintext HTTP, non-RFC1918 IPs, public HTTPS, bad scheme, and malformed pubkey.
    for bad_uri in [
        format!("macrodoc-packs://http://8.8.8.8:18765/catalog.json?pubkey={pub_enc}"),
        format!("macrodoc-packs://http://example.com:18765/catalog.json?pubkey={pub_enc}"),
        format!("macrodoc-packs://https://example.com/catalog.json?pubkey={pub_enc}"),
        format!("macrodoc-packs://http://172.32.0.1:18765/catalog.json?pubkey={pub_enc}"),
        format!("macrodoc-packs://file:///etc/passwd?pubkey={pub_enc}"),
        format!("http://192.168.1.42:18765/catalog.json?pubkey={pub_enc}"),
        "macrodoc-packs://http://192.168.1.42:18765/catalog.json?pubkey=not_a_key".to_owned(),
        "macrodoc-packs://http://192.168.1.42:18765/catalog.json".to_owned(),
    ] {
        assert!(
            parse_pairing_uri(&bad_uri).is_err(),
            "expected rejection for {bad_uri}"
        );
    }
}

async fn serve_catalog_and_archive(
    listener: tokio::net::TcpListener,
    catalog_bytes: Vec<u8>,
    archive_bytes: Vec<u8>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    for _ in 0..2 {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut req_buf = [0u8; 2048];
        let n = sock.read(&mut req_buf).await.unwrap();
        let req = String::from_utf8_lossy(&req_buf[..n]);
        let (ctype, body): (&str, &[u8]) = if req.starts_with("GET /catalog.json ") {
            ("application/json", &catalog_bytes)
        } else {
            ("application/zstd", &archive_bytes)
        };
        let hdr = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        sock.write_all(hdr.as_bytes()).await.unwrap();
        sock.write_all(body).await.unwrap();
    }
}

#[tokio::test]
async fn loopback_http_catalog_and_streaming_lan_install_cleanup_tmp() {
    use tokio::net::TcpListener;

    let root = unique_temp_dir("lan_loopback_install");
    let signer = PackSigningKey::from_seed_bytes([0x77u8; 32]);
    let key_id = *b"MDOCPK01";
    let pub_text = signer.export_minisign_pubkey(key_id, "loopback key");
    let pub_b64 = pub_text.lines().nth(1).unwrap().to_owned();
    let vk = PackVerifyingKey::from_minisign_pubkey(&pub_text).unwrap();

    let payload = b"MODEL-CORE-CV-ONNX";
    let archive = build_tar_zst(&[("mobilenetv4_docseg_320.onnx", payload)]);
    let archive_sha = Sha256Digest(Sha256::digest(&archive).into());
    let file_sha = Sha256Digest(Sha256::digest(payload).into());
    let sig = signer.sign_minisign_sha256(key_id, &archive_sha, "lan", "pack=core-cv");

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://127.0.0.1:{}", addr.port());

    let catalog = PackCatalogDocument {
        schema_version: 1,
        pubkey_minisign: pub_b64.clone(),
        generated_at_epoch: 1_765_411_200,
        packs: vec![LanMirrorDescriptor {
            mirror_base_url: base_url.clone(),
            archive_relpath: "core-cv.tar.zst".into(),
            manifest_relpath: Some("core-cv.manifest.json".into()),
            pack: ModelPackKind::CoreCvCleanRoom,
            expected_sha256: archive_sha,
            archive_bytes: archive.len() as u64,
            signature: sig,
            expected_files: vec![ExpectedPackFile {
                relpath: "mobilenetv4_docseg_320.onnx".into(),
                sha256: file_sha,
            }],
            max_uncompressed_bytes: DEFAULT_MAX_PACK_UNCOMPRESSED_BYTES,
        }],
    };
    let catalog_bytes = serde_json::to_vec(&catalog).unwrap();
    let archive_for_srv = archive.clone();

    let srv = tokio::spawn(serve_catalog_and_archive(
        listener,
        catalog_bytes,
        archive_for_srv,
    ));

    let catalog_url = format!("{base_url}/catalog.json");
    let fetched = fetch_lan_pack_catalog(&catalog_url, &vk).await.unwrap();
    assert_eq!(fetched.packs.len(), 1);
    let rec = fetch_and_install_pack_from_lan_mirror(&root, &fetched.packs[0], &vk)
        .await
        .unwrap();
    srv.await.unwrap();

    assert_eq!(rec.pack_id, "core-cv");
    assert!(!root.join(".tmp").exists(), ".tmp/ must be cleaned up");
    assert!(root.join("core-cv/mobilenetv4_docseg_320.onnx").is_file());
    fs::remove_dir_all(&root).ok();
}

#[tokio::test]
async fn cross_pack_substitution_in_catalog_and_descriptor_is_rejected() {
    use tokio::net::TcpListener;

    let root = unique_temp_dir("cross_pack_sub_reject");
    let signer = PackSigningKey::from_seed_bytes([0x66u8; 32]);
    let key_id = *b"MDOCPK01";
    let pub_text = signer.export_minisign_pubkey(key_id, "cross-pack test key");
    let pub_b64 = pub_text.lines().nth(1).unwrap().to_owned();
    let vk = PackVerifyingKey::from_minisign_pubkey(&pub_text).unwrap();

    // Build and legitimately sign a `ppocrv5-base` archive with `pack=ppocrv5-base`.
    let ocr_payload = b"PPOCR-DET-ONNX-BYTES";
    let ocr_archive = build_tar_zst(&[("ppocrv5_mobile_det.onnx", ocr_payload)]);
    let ocr_sha = Sha256Digest(Sha256::digest(&ocr_archive).into());
    let ocr_file_sha = Sha256Digest(Sha256::digest(ocr_payload).into());
    let ocr_sig = signer.sign_minisign_sha256(
        key_id,
        &ocr_sha,
        "ppocrv5-base archive",
        "pack=ppocrv5-base spdx=Apache-2.0",
    );

    // 1. Direct descriptor substitution into `core-cv` fails on both byte & streaming file paths.
    let substituted_desc = PackInstallDescriptor {
        pack: ModelPackKind::CoreCvCleanRoom,
        expected_sha256: ocr_sha,
        signature: ocr_sig.clone(),
        expected_files: vec![ExpectedPackFile {
            relpath: "ppocrv5_mobile_det.onnx".into(),
            sha256: ocr_file_sha,
        }],
        max_uncompressed_bytes: DEFAULT_MAX_PACK_UNCOMPRESSED_BYTES,
    };
    let err_bytes =
        install_pack_from_tar_zst_bytes(&root, &substituted_desc, &vk, &ocr_archive).unwrap_err();
    assert!(matches!(
        err_bytes,
        ModelPackError::SignatureVerificationFailed
    ));
    assert_eq!(count_entries_recursive(&root), 0);

    let archive_file = unique_temp_dir("ppocrv5_sub").with_extension("tar.zst");
    fs::write(&archive_file, &ocr_archive).unwrap();
    let err_file =
        install_pack_from_tar_zst_file(&root, &substituted_desc, &vk, &archive_file).unwrap_err();
    fs::remove_file(&archive_file).ok();
    assert!(matches!(
        err_file,
        ModelPackError::SignatureVerificationFailed
    ));
    assert_eq!(count_entries_recursive(&root), 0);

    // 2. Signature without `pack=<id>` in trusted_comment is also rejected.
    let sig_no_pack =
        signer.sign_minisign_sha256(key_id, &ocr_sha, "missing pack id", "spdx=Apache-2.0");
    let err_missing_pack = verify_pack_signature_for_digest(
        &vk,
        &sig_no_pack,
        &ocr_sha,
        &ModelPackKind::CoreCvCleanRoom.pack_id(),
    )
    .unwrap_err();
    assert!(matches!(
        err_missing_pack,
        ModelPackError::InvalidSignatureFormat(_)
    ));

    // 3. Unsigned `catalog.json` placing `ppocrv5-base`'s `.tar.zst` + `.minisig` into the `core-cv` slot is rejected.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://127.0.0.1:{}", addr.port());
    let poisoned_mirror = LanMirrorDescriptor {
        mirror_base_url: base_url.clone(),
        archive_relpath: "ppocrv5-base.tar.zst".into(),
        manifest_relpath: Some("ppocrv5-base.manifest.json".into()),
        pack: ModelPackKind::CoreCvCleanRoom,
        expected_sha256: ocr_sha,
        archive_bytes: ocr_archive.len() as u64,
        signature: ocr_sig,
        expected_files: vec![],
        max_uncompressed_bytes: DEFAULT_MAX_PACK_UNCOMPRESSED_BYTES,
    };
    let poisoned_catalog = PackCatalogDocument {
        schema_version: 1,
        pubkey_minisign: pub_b64,
        generated_at_epoch: 1_765_411_200,
        packs: vec![poisoned_mirror.clone()],
    };
    let catalog_bytes = serde_json::to_vec(&poisoned_catalog).unwrap();
    let ocr_archive_srv = ocr_archive.clone();
    let srv = tokio::spawn(serve_catalog_and_archive(
        listener,
        catalog_bytes,
        ocr_archive_srv,
    ));

    let catalog_err = fetch_lan_pack_catalog(&format!("{base_url}/catalog.json"), &vk)
        .await
        .unwrap_err();
    assert!(matches!(
        catalog_err,
        ModelPackError::SignatureVerificationFailed
    ));

    let mirror_err = fetch_and_install_pack_from_lan_mirror(&root, &poisoned_mirror, &vk)
        .await
        .unwrap_err();
    assert!(matches!(
        mirror_err,
        ModelPackError::SignatureVerificationFailed
    ));
    assert_eq!(count_entries_recursive(&root), 0);

    srv.await.unwrap();
    fs::remove_dir_all(&root).ok();
}

#[test]
fn bundled_ppocrv5_sha256_sidecar_resolves_without_installed_receipt() {
    let root = std::env::temp_dir().join(format!("macrodoc_ppocr_sidecar_{}", std::process::id()));
    fs::remove_dir_all(&root).ok();
    let dir = root.join("ppocrv5-base");
    fs::create_dir_all(&dir).unwrap();
    let model_bytes = b"ppocrv5-test-weights";
    let model_path = dir.join("ppocrv5_mobile_det.onnx");
    fs::write(&model_path, model_bytes).unwrap();
    let digest = Sha256Digest(Sha256::digest(model_bytes).into());
    fs::write(
        dir.join("ppocrv5-base-models.sha256"),
        format!("{}  ppocrv5_mobile_det.onnx\n", digest.to_hex()),
    )
    .unwrap();

    let resolved = resolve_verified_model_file(
        &root,
        Some(&ModelPackKind::PpOcrV5Base),
        "ppocrv5_mobile_det.onnx",
        None,
    )
    .unwrap();
    assert_eq!(resolved, model_path);

    // Tampered file fails SHA-256 verification cleanly
    fs::write(&model_path, b"corrupted").unwrap();
    assert!(matches!(
        resolve_verified_model_file(
            &root,
            Some(&ModelPackKind::PpOcrV5Base),
            "ppocrv5_mobile_det.onnx",
            None
        ),
        Err(ModelPackError::Sha256Mismatch { .. })
    ));
    fs::remove_dir_all(&root).ok();
}
