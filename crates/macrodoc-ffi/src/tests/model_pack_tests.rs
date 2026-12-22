// SPDX-License-Identifier: MPL-2.0

use std::path::PathBuf;

use macrodoc_engine::{
    DEFAULT_MAX_PACK_UNCOMPRESSED_BYTES, LanMirrorDescriptor, ModelPackKind, PackCatalogDocument,
    PackInstallDescriptor, PackSignature, PackSigningKey, build_deterministic_tar_zst,
};
use macrodoc_imaging::Sha256Digest;
use sha2::{Digest, Sha256};

use crate::{
    FfiControlError, FfiModelPackKind, MODELS_ROOT_TEST_MUTEX, bump_models_epoch,
    current_models_root, macrodoc_control_fetch_lan_pack_catalog,
    macrodoc_control_install_pack_from_file, macrodoc_control_install_pack_from_lan,
    macrodoc_control_list_model_packs, macrodoc_control_parse_pack_pairing_uri,
    macrodoc_control_remove_model_pack, macrodoc_control_set_models_root,
    macrodoc_control_verify_model_pack, models_root_lock,
};

use super::{
    TempTestDir, TestFrameEngine, TestHardwareSurface, make_nv12_frame, synthesize_document_nv12,
};

async fn serve_pack_http_requests(
    listener: tokio::net::TcpListener,
    cat_bytes: Vec<u8>,
    arch_bytes: Vec<u8>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    for _ in 0..3 {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 2048];
        let n = sock.read(&mut buf).await.unwrap();
        let req = String::from_utf8_lossy(&buf[..n]);
        let is_catalog = req.starts_with("GET /catalog.json ");
        let ctype = if is_catalog {
            "application/json"
        } else {
            "application/zstd"
        };
        let body: &[u8] = if is_catalog { &cat_bytes } else { &arch_bytes };
        let hdr = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        sock.write_all(hdr.as_bytes()).await.unwrap();
        sock.write_all(body).await.unwrap();
    }
}

fn spawn_loopback_pack_server(
    rt: &tokio::runtime::Runtime,
    pubkey_b64: &str,
    archive: &[u8],
    archive_sha: Sha256Digest,
    signature: PackSignature,
) -> (String, tokio::task::JoinHandle<()>) {
    use tokio::net::TcpListener;

    rt.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let base_url = format!("http://127.0.0.1:{port}");
        let catalog_doc = PackCatalogDocument {
            schema_version: 1,
            pubkey_minisign: pubkey_b64.to_owned(),
            generated_at_epoch: 1_765_411_200,
            packs: vec![LanMirrorDescriptor {
                mirror_base_url: base_url.clone(),
                archive_relpath: "core-cv.tar.zst".into(),
                manifest_relpath: Some("core-cv.manifest.json".into()),
                pack: ModelPackKind::CoreCvCleanRoom,
                expected_sha256: archive_sha,
                archive_bytes: archive.len() as u64,
                signature,
                expected_files: vec![],
                max_uncompressed_bytes: DEFAULT_MAX_PACK_UNCOMPRESSED_BYTES,
            }],
        };
        let cat_bytes = serde_json::to_vec(&catalog_doc).unwrap();
        let handle = tokio::spawn(serve_pack_http_requests(
            listener,
            cat_bytes,
            archive.to_vec(),
        ));
        (format!("{base_url}/catalog.json"), handle)
    })
}

struct SignedTestPack {
    signer: PackSigningKey,
    key_id: [u8; 8],
    pubkey_b64: String,
    archive: Vec<u8>,
    archive_sha: Sha256Digest,
    desc: PackInstallDescriptor,
    archive_path: PathBuf,
    manifest_path: PathBuf,
}

fn write_signed_core_cv_pack(
    tmp: &TempTestDir,
    seed: u8,
    docseg: &[u8],
    uvdoc: &[u8],
) -> SignedTestPack {
    let signer = PackSigningKey::from_seed_bytes([seed; 32]);
    let key_id = *b"MDOCPK01";
    let pubkey_full = signer.export_minisign_pubkey(key_id, "ffi test key");
    let pubkey_b64 = pubkey_full.lines().nth(1).unwrap().to_owned();
    let archive = build_deterministic_tar_zst(&[
        ("mobilenetv4_docseg_320.onnx", docseg),
        ("uvdoc_crease_65x45.onnx", uvdoc),
    ])
    .unwrap();
    let archive_sha = Sha256Digest(Sha256::digest(&archive).into());
    let sig = signer.sign_minisign_sha256(key_id, &archive_sha, "ffi", "pack=core-cv");
    let desc = PackInstallDescriptor {
        pack: ModelPackKind::CoreCvCleanRoom,
        expected_sha256: archive_sha,
        signature: sig,
        expected_files: vec![],
        max_uncompressed_bytes: DEFAULT_MAX_PACK_UNCOMPRESSED_BYTES,
    };
    let archive_path = tmp.join("core-cv.tar.zst");
    let manifest_path = tmp.join("core-cv.manifest.json");
    std::fs::write(&archive_path, &archive).unwrap();
    std::fs::write(&manifest_path, serde_json::to_vec_pretty(&desc).unwrap()).unwrap();
    SignedTestPack {
        signer,
        key_id,
        pubkey_b64,
        archive,
        archive_sha,
        desc,
        archive_path,
        manifest_path,
    }
}

#[test]
fn wave0_pack_control_plane_sets_models_root_and_removes_packs() {
    let _guard = MODELS_ROOT_TEST_MUTEX.lock().unwrap();
    let tmp = TempTestDir::new("macrodoc_ffi_wave0_packs");
    let models_root = tmp.join("models");
    std::fs::create_dir_all(models_root.join("core-cv")).unwrap();
    let models_str = models_root.to_string_lossy().into_owned();

    let prev = current_models_root();
    macrodoc_control_set_models_root(models_str.clone()).unwrap();
    assert_eq!(
        current_models_root().expect("MODELS_ROOT should be set"),
        std::fs::canonicalize(&models_root).unwrap()
    );

    let statuses = macrodoc_control_list_model_packs(models_str.clone()).unwrap();
    assert!(
        statuses
            .iter()
            .any(|s| s.pack_id == "core-cv" && s.kind == FfiModelPackKind::CoreCv)
    );
    assert!(macrodoc_control_remove_model_pack(models_str.clone(), "core-cv".to_owned()).unwrap());
    assert!(!macrodoc_control_remove_model_pack(models_str.clone(), "core-cv".to_owned()).unwrap());
    assert!(matches!(
        macrodoc_control_remove_model_pack(models_str.clone(), "../escape".to_owned()),
        Err(FfiControlError::InvalidIdentifier(_))
    ));

    let pack = write_signed_core_cv_pack(&tmp, 0x24, b"DOCSEG", b"UVDOC");
    let pub_enc = pack
        .pubkey_b64
        .replace('+', "%2B")
        .replace('/', "%2F")
        .replace('=', "%3D");
    let parsed = macrodoc_control_parse_pack_pairing_uri(format!(
        "macrodoc-packs://http://127.0.0.1:18765/catalog.json?pubkey={pub_enc}"
    ))
    .unwrap();
    assert_eq!(parsed.catalog_url, "http://127.0.0.1:18765/catalog.json");
    assert_eq!(parsed.pubkey_minisign, pack.pubkey_b64);
    assert_eq!((parsed.host.as_str(), parsed.port), ("127.0.0.1", 18765));
    assert!(matches!(
        macrodoc_control_parse_pack_pairing_uri(format!(
            "macrodoc-packs://http://8.8.8.8:18765/catalog.json?pubkey={pub_enc}"
        )),
        Err(FfiControlError::InvalidConfig(_))
    ));

    let bad_sig_manifest = tmp.join("bad.manifest.json");
    let mut bad_desc = pack.desc.clone();
    bad_desc.signature = pack.signer.sign_minisign_sha256(
        pack.key_id,
        &Sha256Digest([0xAA; 32]),
        "bad",
        "pack=core-cv",
    );
    std::fs::write(
        &bad_sig_manifest,
        serde_json::to_vec_pretty(&bad_desc).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        macrodoc_control_install_pack_from_file(
            models_str.clone(),
            pack.archive_path.to_string_lossy().into_owned(),
            bad_sig_manifest.to_string_lossy().into_owned(),
            pack.pubkey_b64.clone(),
        ),
        Err(FfiControlError::InvalidConfig(_))
    ));
    assert!(!models_root.join("core-cv").exists());

    let installed = macrodoc_control_install_pack_from_file(
        models_str.clone(),
        pack.archive_path.to_string_lossy().into_owned(),
        pack.manifest_path.to_string_lossy().into_owned(),
        pack.pubkey_b64.clone(),
    )
    .unwrap();
    assert_eq!(installed.pack_id, "core-cv");
    assert_eq!(installed.kind, FfiModelPackKind::CoreCv);
    assert_eq!(installed.file_count, 2);

    let rt = tokio::runtime::Runtime::new().unwrap();
    let (catalog_url, srv) = spawn_loopback_pack_server(
        &rt,
        &pack.pubkey_b64,
        &pack.archive,
        pack.archive_sha,
        pack.desc.signature.clone(),
    );
    let entries =
        macrodoc_control_fetch_lan_pack_catalog(catalog_url.clone(), pack.pubkey_b64.clone())
            .unwrap();
    assert_eq!(entries.len(), 1);
    assert!(entries[0].installed);
    assert!(macrodoc_control_remove_model_pack(models_str.clone(), "core-cv".to_owned()).unwrap());
    let lan_installed = macrodoc_control_install_pack_from_lan(
        models_str,
        catalog_url,
        "core-cv".to_owned(),
        pack.pubkey_b64,
    )
    .unwrap();
    assert_eq!(lan_installed.pack_id, "core-cv");
    assert_eq!(lan_installed.file_count, 2);
    rt.block_on(srv).unwrap();

    *models_root_lock().write().unwrap() = prev;
    bump_models_epoch();
}

#[test]
fn frame_plane_cv_cache_fallback_and_tamper_gate_uses_models_root() {
    let _guard = MODELS_ROOT_TEST_MUTEX.lock().unwrap();
    let tmp = TempTestDir::new("macrodoc_ffi_cv_cache");
    let models_root = tmp.join("models");
    let spool_root = tmp.join("spool");
    std::fs::create_dir_all(&models_root).unwrap();
    std::fs::create_dir_all(&spool_root).unwrap();

    let prev = current_models_root();
    macrodoc_control_set_models_root(models_root.to_string_lossy().into_owned()).unwrap();

    let (w, h) = (320u32, 240u32);
    let (y_plane, uv_plane) = synthesize_document_nv12(w, h);
    let surf = TestHardwareSurface::new_nv12(w, h, &y_plane, &uv_plane);
    let mut frame = make_nv12_frame(surf.as_ptr(), w, h, 6_000_000);
    frame.flags = crate::frame_plane::FRAME_FLAG_AF_SETTLED;
    let eng = TestFrameEngine::new(&spool_root);

    assert_eq!(eng.analyze_viewfinder(&frame).0, 0);
    let (rc, page_id) = eng.submit_still(1, &frame);
    assert_eq!(rc, 0);
    assert_eq!(eng.redewarp(page_id, None, 0), 0);

    // Corrupt core-cv ONNX + mismatched sha256 manifest, reload models_root, and verify fail-closed -7.
    let core_dir = models_root.join("core-cv");
    std::fs::create_dir_all(&core_dir).unwrap();
    std::fs::write(core_dir.join("mobilenetv4_docseg_320.onnx"), b"CORRUPT").unwrap();
    std::fs::write(
        core_dir.join("core-cv-models.sha256"),
        format!("{}  mobilenetv4_docseg_320.onnx\n", "00".repeat(32)),
    )
    .unwrap();
    macrodoc_control_set_models_root(models_root.to_string_lossy().into_owned()).unwrap();
    assert_eq!(eng.analyze_viewfinder(&frame).0, -7);

    *models_root_lock().write().unwrap() = prev;
    bump_models_epoch();
}

#[test]
fn verify_model_pack_detects_one_byte_tamper_and_bounded_manifest_rejects_oversized() {
    let tmp = TempTestDir::new("macrodoc_ffi_verify_pack");
    let models_root = tmp.join("models");
    std::fs::create_dir_all(&models_root).unwrap();
    let models_str = models_root.to_string_lossy().into_owned();

    let docseg = b"DOCSEG-MODEL-BYTES-123456";
    let uvdoc = b"UVDOC-MODEL-BYTES-123456";
    let pack = write_signed_core_cv_pack(&tmp, 0x33, docseg, uvdoc);

    // Reject > 2 MiB manifest file before JSON parsing.
    let oversized_manifest = tmp.join("oversized.manifest.json");
    std::fs::write(&oversized_manifest, vec![b' '; 2 * 1024 * 1024 + 1]).unwrap();
    let oversized_err = macrodoc_control_install_pack_from_file(
        models_str.clone(),
        pack.archive_path.to_string_lossy().into_owned(),
        oversized_manifest.to_string_lossy().into_owned(),
        pack.pubkey_b64.clone(),
    )
    .unwrap_err();
    assert!(matches!(oversized_err, FfiControlError::InvalidConfig(_)));

    macrodoc_control_install_pack_from_file(
        models_str.clone(),
        pack.archive_path.to_string_lossy().into_owned(),
        pack.manifest_path.to_string_lossy().into_owned(),
        pack.pubkey_b64,
    )
    .unwrap();

    let status =
        macrodoc_control_verify_model_pack(models_str.clone(), "core-cv".to_owned()).unwrap();
    assert!(status.installed);
    assert_eq!(status.pack_id, "core-cv");
    assert_eq!(status.total_bytes, (docseg.len() + uvdoc.len()) as u64);

    let installed_docseg = models_root.join("core-cv/mobilenetv4_docseg_320.onnx");
    let mut tampered = std::fs::read(&installed_docseg).unwrap();
    tampered[0] ^= 0x01;
    std::fs::write(&installed_docseg, &tampered).unwrap();

    let tamper_err =
        macrodoc_control_verify_model_pack(models_str, "core-cv".to_owned()).unwrap_err();
    assert!(matches!(tamper_err, FfiControlError::InvalidConfig(_)));
}
