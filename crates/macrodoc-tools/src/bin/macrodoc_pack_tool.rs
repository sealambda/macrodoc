// SPDX-License-Identifier: MPL-2.0

//! Deterministic Ed25519 / `minisign` `.tar.zst` model-pack builder, signer, and verifier (`m-models`).

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{BufWriter, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use macrodoc_engine::{
    DEFAULT_MAX_PACK_UNCOMPRESSED_BYTES, ExpectedPackFile, LanMirrorDescriptor, ModelPackKind,
    PackCatalogDocument, PackInstallDescriptor, PackSignature, PackSigningKey, PackVerifyingKey,
    install_pack_from_tar_zst_file, verify_installed_pack, verify_pack_signature_for_digest,
    verify_pack_signature_for_pack,
};
use macrodoc_imaging::{Sha256Digest, sanitize_git_relpath};
use sha2::{Digest, Sha256};

const FIXED_KEY_ID: [u8; 8] = *b"MDOCPK01";

fn parse_pack_kind(s: &str) -> Result<ModelPackKind, String> {
    match s {
        "core-cv" | "core-cv-clean-room" => Ok(ModelPackKind::CoreCvCleanRoom),
        "ppocrv5-base" => Ok(ModelPackKind::PpOcrV5Base),
        _ => {
            if let Some(script) = s.strip_prefix("ppocrv5-script-") {
                let kind = ModelPackKind::PpOcrV5PerScript {
                    script: script.to_owned(),
                };
                kind.validate().map_err(|e| e.to_string())?;
                Ok(kind)
            } else {
                Err(format!("unknown pack kind '{s}'"))
            }
        }
    }
}

fn decode_seed_hex(hex: &str) -> Result<[u8; 32], String> {
    let trimmed = hex.trim();
    if trimmed.len() != 64 {
        return Err(format!(
            "expected 64 hex chars for seed, got {}",
            trimmed.len()
        ));
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = u8::from_str_radix(&trimmed[i * 2..i * 2 + 2], 16)
            .map_err(|e| format!("invalid hex in seed: {e}"))?;
    }
    Ok(out)
}

fn fill_os_random_32() -> Result<[u8; 32], String> {
    let mut seed = [0u8; 32];
    let mut f = File::open("/dev/urandom").map_err(|e| format!("open /dev/urandom: {e}"))?;
    f.read_exact(&mut seed)
        .map_err(|e| format!("read /dev/urandom: {e}"))?;
    Ok(seed)
}

fn cmd_keygen(out_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(out_dir).map_err(|e| format!("mkdir {}: {e}", out_dir.display()))?;
    let seed = fill_os_random_32()?;
    let sk = PackSigningKey::from_seed_bytes(seed);
    let pub_text = sk.export_minisign_pubkey(FIXED_KEY_ID, "Macrodoc Model Pack Key v1");
    let seed_hex: String = seed.iter().map(|b| format!("{b:02x}")).collect();
    let seed_path = out_dir.join("pack-signing.seed.hex");
    fs::write(&seed_path, format!("{seed_hex}\n")).map_err(|e| format!("write seed: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&seed_path, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("chmod {}: {e}", seed_path.display()))?;
    }
    fs::write(out_dir.join("pack-verifying.pub"), pub_text)
        .map_err(|e| format!("write pubkey: {e}"))?;
    println!(
        "Generated OS-random Ed25519/minisign pack keys in {}",
        out_dir.display()
    );
    Ok(())
}

fn collect_relpaths(root: &Path, cur: &Path, out: &mut BTreeSet<String>) -> Result<(), String> {
    let entries = fs::read_dir(cur).map_err(|e| format!("readdir {}: {e}", cur.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("dir entry: {e}"))?;
        let p = entry.path();
        if p.is_dir() {
            collect_relpaths(root, &p, out)?;
        } else if p.is_file() {
            let rel = p
                .strip_prefix(root)
                .map_err(|e| format!("strip prefix: {e}"))?
                .to_string_lossy()
                .replace('\\', "/");
            let clean = sanitize_git_relpath(&rel).map_err(|e| format!("relpath {rel}: {e}"))?;
            out.insert(clean);
        }
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<Sha256Digest, String> {
    let mut f = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(Sha256Digest(hasher.finalize().into()))
}

fn cmd_pack(
    kind_str: &str,
    seed_path: &Path,
    src_dir: &Path,
    out_pack: &Path,
    out_manifest: &Path,
) -> Result<(), String> {
    let pack_kind = parse_pack_kind(kind_str)?;
    pack_kind
        .validate()
        .map_err(|e| format!("validate pack: {e}"))?;

    let seed_hex = fs::read_to_string(seed_path)
        .map_err(|e| format!("read seed {}: {e}", seed_path.display()))?;
    let seed = decode_seed_hex(&seed_hex)?;
    let sk = PackSigningKey::from_seed_bytes(seed);

    let mut relpaths = BTreeSet::new();
    collect_relpaths(src_dir, src_dir, &mut relpaths)?;
    if relpaths.is_empty() {
        return Err(format!("no files found in {}", src_dir.display()));
    }

    if let Some(parent) = out_pack.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    if let Some(parent) = out_manifest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }

    let mtime_secs = std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(1_765_411_200);

    let mut expected_files = Vec::with_capacity(relpaths.len());
    {
        let out_file =
            File::create(out_pack).map_err(|e| format!("create {}: {e}", out_pack.display()))?;
        let writer = BufWriter::with_capacity(64 * 1024, out_file);
        let zstd_enc =
            zstd::stream::write::Encoder::new(writer, 3).map_err(|e| format!("zstd init: {e}"))?;
        let mut builder = tar::Builder::new(zstd_enc);
        builder.mode(tar::HeaderMode::Deterministic);
        for rel in &relpaths {
            let full_path = src_dir.join(rel);
            let meta = fs::metadata(&full_path)
                .map_err(|e| format!("stat {}: {e}", full_path.display()))?;
            expected_files.push(ExpectedPackFile {
                relpath: rel.clone(),
                sha256: sha256_file(&full_path)?,
            });
            let mut hdr = tar::Header::new_gnu();
            hdr.set_size(meta.len());
            hdr.set_mode(0o644);
            hdr.set_uid(0);
            hdr.set_gid(0);
            hdr.set_mtime(mtime_secs);
            hdr.set_cksum();
            let f =
                File::open(&full_path).map_err(|e| format!("open {}: {e}", full_path.display()))?;
            builder
                .append_data(&mut hdr, rel, f)
                .map_err(|e| format!("tar append {rel}: {e}"))?;
        }
        let zstd_enc = builder
            .into_inner()
            .map_err(|e| format!("tar finish: {e}"))?;
        let mut writer = zstd_enc.finish().map_err(|e| format!("zstd finish: {e}"))?;
        std::io::Write::flush(&mut writer)
            .map_err(|e| format!("flush {}: {e}", out_pack.display()))?;
        writer
            .get_ref()
            .sync_all()
            .map_err(|e| format!("sync {}: {e}", out_pack.display()))?;
    }

    let out_len = fs::metadata(out_pack)
        .map_err(|e| format!("stat {}: {e}", out_pack.display()))?
        .len();
    let archive_sha = sha256_file(out_pack)?;
    let sig = sk.sign_minisign_sha256(
        FIXED_KEY_ID,
        &archive_sha,
        "macrodoc model pack archive",
        &format!(
            "pack={} spdx={}",
            pack_kind.pack_id(),
            pack_kind.spdx_license()
        ),
    );
    let desc = PackInstallDescriptor {
        pack: pack_kind.clone(),
        expected_sha256: archive_sha,
        signature: sig,
        expected_files,
        max_uncompressed_bytes: DEFAULT_MAX_PACK_UNCOMPRESSED_BYTES,
    };
    let manifest_json =
        serde_json::to_vec_pretty(&desc).map_err(|e| format!("json serialize: {e}"))?;
    fs::write(out_manifest, manifest_json)
        .map_err(|e| format!("write {}: {e}", out_manifest.display()))?;

    println!(
        "Packed {} -> {} ({} bytes, sha256={})",
        pack_kind.pack_id(),
        out_pack.display(),
        out_len,
        archive_sha.to_hex()
    );
    Ok(())
}

fn extract_minisign_pubkey_line(pub_text: &str) -> Result<String, String> {
    pub_text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("untrusted comment:"))
        .map(str::to_owned)
        .ok_or_else(|| "empty minisign pubkey file".to_owned())
}

fn build_verified_mirror_descriptor(
    packs_dir: &Path,
    vk: &PackVerifyingKey,
    clean_base: &str,
    slug: &str,
) -> Result<LanMirrorDescriptor, String> {
    let manifest_name = format!("{slug}.manifest.json");
    let archive_name = format!("{slug}.tar.zst");
    let manifest_path = packs_dir.join(&manifest_name);
    let archive_path = packs_dir.join(&archive_name);
    if !archive_path.is_file() {
        return Err(format!(
            "missing archive {} for manifest {}",
            archive_path.display(),
            manifest_path.display()
        ));
    }
    let manifest_bytes =
        fs::read(&manifest_path).map_err(|e| format!("read {}: {e}", manifest_path.display()))?;
    let desc: PackInstallDescriptor = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| format!("parse {}: {e}", manifest_path.display()))?;
    desc.pack
        .validate()
        .map_err(|e| format!("invalid pack in {manifest_name}: {e}"))?;

    let actual_sha = sha256_file(&archive_path)?;
    if !actual_sha.ct_eq(&desc.expected_sha256) {
        return Err(format!(
            "sha256 mismatch for {}: manifest={} actual={}",
            archive_path.display(),
            desc.expected_sha256.to_hex(),
            actual_sha.to_hex()
        ));
    }
    let pack_id = desc.pack.pack_id();
    match &desc.signature {
        PackSignature::MinisignSha256 { .. } => {
            verify_pack_signature_for_digest(vk, &desc.signature, &actual_sha, &pack_id)
                .map_err(|e| format!("signature check failed for {archive_name}: {e}"))?;
        }
        _ => {
            let archive_bytes = fs::read(&archive_path)
                .map_err(|e| format!("read {}: {e}", archive_path.display()))?;
            verify_pack_signature_for_pack(vk, &desc.signature, &archive_bytes, &pack_id)
                .map_err(|e| format!("signature check failed for {archive_name}: {e}"))?;
        }
    }

    let archive_bytes = fs::metadata(&archive_path)
        .map_err(|e| format!("stat {}: {e}", archive_path.display()))?
        .len();

    let mirror = LanMirrorDescriptor {
        mirror_base_url: clean_base.to_owned(),
        archive_relpath: archive_name,
        manifest_relpath: Some(manifest_name),
        pack: desc.pack,
        expected_sha256: desc.expected_sha256,
        archive_bytes,
        signature: desc.signature,
        expected_files: desc.expected_files,
        max_uncompressed_bytes: desc.max_uncompressed_bytes,
    };
    mirror
        .resolved_archive_url()
        .map_err(|e| format!("invalid mirror URL: {e}"))?;
    Ok(mirror)
}

fn cmd_catalog(
    packs_dir: &Path,
    pubkey_path: &Path,
    base_url: &str,
    out_catalog: &Path,
) -> Result<(), String> {
    let pub_text = fs::read_to_string(pubkey_path)
        .map_err(|e| format!("read {}: {e}", pubkey_path.display()))?;
    let vk = PackVerifyingKey::from_minisign_pubkey(&pub_text)
        .map_err(|e| format!("parse pubkey: {e}"))?;
    let pubkey_line = extract_minisign_pubkey_line(&pub_text)?;

    let clean_base = base_url.trim().trim_end_matches('/').to_owned();
    if !clean_base.starts_with("http://") && !clean_base.starts_with("https://") {
        return Err(format!(
            "--base-url must start with http:// or https://: {clean_base}"
        ));
    }

    let mut manifest_slugs = BTreeSet::new();
    for entry in
        fs::read_dir(packs_dir).map_err(|e| format!("readdir {}: {e}", packs_dir.display()))?
    {
        let entry = entry.map_err(|e| format!("dir entry: {e}"))?;
        let p = entry.path();
        if p.is_file()
            && let Some(slug) = p
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|name| name.strip_suffix(".manifest.json"))
        {
            manifest_slugs.insert(slug.to_owned());
        }
    }
    if manifest_slugs.is_empty() {
        return Err(format!(
            "no *.manifest.json packs found in {}",
            packs_dir.display()
        ));
    }

    let mut packs = Vec::with_capacity(manifest_slugs.len());
    for slug in manifest_slugs {
        packs.push(build_verified_mirror_descriptor(
            packs_dir,
            &vk,
            &clean_base,
            &slug,
        )?);
    }

    let generated_at_epoch = std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        });

    let doc = PackCatalogDocument {
        schema_version: 1,
        pubkey_minisign: pubkey_line,
        generated_at_epoch,
        packs,
    };

    if let Some(parent) = out_catalog.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let catalog_json =
        serde_json::to_vec_pretty(&doc).map_err(|e| format!("serialize catalog: {e}"))?;
    fs::write(out_catalog, catalog_json)
        .map_err(|e| format!("write {}: {e}", out_catalog.display()))?;
    println!(
        "Wrote catalog ({} packs) -> {}",
        doc.packs.len(),
        out_catalog.display()
    );
    Ok(())
}

fn cmd_install(
    manifest_path: &Path,
    pack_path: &Path,
    pubkey_path: &Path,
    install_root: &Path,
) -> Result<(), String> {
    let manifest_bytes =
        fs::read(manifest_path).map_err(|e| format!("read {}: {e}", manifest_path.display()))?;
    let desc: PackInstallDescriptor = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| format!("parse {}: {e}", manifest_path.display()))?;
    let pub_text = fs::read_to_string(pubkey_path)
        .map_err(|e| format!("read {}: {e}", pubkey_path.display()))?;
    let vk = PackVerifyingKey::from_minisign_pubkey(&pub_text)
        .map_err(|e| format!("parse pubkey: {e}"))?;

    let installed = install_pack_from_tar_zst_file(install_root, &desc, &vk, pack_path)
        .map_err(|e| format!("install pack: {e}"))?;
    let verified = verify_installed_pack(install_root, &desc.pack)
        .map_err(|e| format!("verify installed pack: {e}"))?;
    println!(
        "Installed & verified {} ({} files, {} bytes) at {}",
        installed.pack_id,
        installed.files.len(),
        installed.total_bytes,
        verified.pack_dir.display()
    );
    Ok(())
}

fn take_arg(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    args.next()
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn run_cli(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let cmd = args
        .next()
        .ok_or_else(|| "Usage: macrodoc-pack-tool <keygen|pack|install|catalog> ...".to_owned())?;

    match cmd.as_str() {
        "keygen" => {
            let mut out_dir = None;
            while let Some(a) = args.next() {
                match a.as_str() {
                    "--out-dir" => out_dir = Some(PathBuf::from(take_arg(&mut args, &a)?)),
                    other => return Err(format!("unknown flag: {other}")),
                }
            }
            match out_dir {
                Some(d) => cmd_keygen(&d),
                None => Err("--out-dir is required".into()),
            }
        }
        "pack" => {
            let (mut kind, mut seed, mut src, mut out_p, mut out_m) =
                (None, None, None, None, None);
            while let Some(a) = args.next() {
                match a.as_str() {
                    "--kind" => kind = Some(take_arg(&mut args, &a)?),
                    "--seed" => seed = Some(PathBuf::from(take_arg(&mut args, &a)?)),
                    "--src-dir" => src = Some(PathBuf::from(take_arg(&mut args, &a)?)),
                    "--out-pack" => out_p = Some(PathBuf::from(take_arg(&mut args, &a)?)),
                    "--out-manifest" => out_m = Some(PathBuf::from(take_arg(&mut args, &a)?)),
                    other => return Err(format!("unknown flag: {other}")),
                }
            }
            match (kind, seed, src, out_p, out_m) {
                (Some(k), Some(se), Some(sr), Some(op), Some(om)) => {
                    cmd_pack(&k, &se, &sr, &op, &om)
                }
                _ => Err("pack requires --kind --seed --src-dir --out-pack --out-manifest".into()),
            }
        }
        "install" => {
            let (mut man, mut pack, mut pk, mut root) = (None, None, None, None);
            while let Some(a) = args.next() {
                match a.as_str() {
                    "--manifest" => man = Some(PathBuf::from(take_arg(&mut args, &a)?)),
                    "--pack" => pack = Some(PathBuf::from(take_arg(&mut args, &a)?)),
                    "--pubkey" => pk = Some(PathBuf::from(take_arg(&mut args, &a)?)),
                    "--install-root" => root = Some(PathBuf::from(take_arg(&mut args, &a)?)),
                    other => return Err(format!("unknown flag: {other}")),
                }
            }
            match (man, pack, pk, root) {
                (Some(m), Some(p), Some(k), Some(r)) => cmd_install(&m, &p, &k, &r),
                _ => Err("install requires --manifest --pack --pubkey --install-root".into()),
            }
        }
        "catalog" => {
            let (mut packs_dir, mut pubkey, mut base_url, mut out) = (None, None, None, None);
            while let Some(a) = args.next() {
                match a.as_str() {
                    "--packs-dir" => packs_dir = Some(PathBuf::from(take_arg(&mut args, &a)?)),
                    "--pubkey" => pubkey = Some(PathBuf::from(take_arg(&mut args, &a)?)),
                    "--base-url" => base_url = Some(take_arg(&mut args, &a)?),
                    "--out" => out = Some(PathBuf::from(take_arg(&mut args, &a)?)),
                    other => return Err(format!("unknown flag: {other}")),
                }
            }
            match (packs_dir, pubkey, base_url, out) {
                (Some(pd), Some(pk), Some(bu), Some(o)) => cmd_catalog(&pd, &pk, &bu, &o),
                _ => Err("catalog requires --packs-dir --pubkey --base-url --out".into()),
            }
        }
        other => Err(format!("unknown subcommand '{other}'")),
    }
}

fn main() {
    if let Err(e) = run_cli(std::env::args().skip(1)) {
        eprintln!("ERROR: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remove_dir_if_exists(dir: &Path) {
        if let Err(err) = fs::remove_dir_all(dir) {
            assert_eq!(
                err.kind(),
                std::io::ErrorKind::NotFound,
                "remove {}: {err}",
                dir.display()
            );
        }
    }

    #[test]
    fn pack_tool_core_cv_streaming_sign_catalog_and_install() {
        let base =
            std::env::temp_dir().join(format!("macrodoc_pack_tool_test_{}", std::process::id()));
        remove_dir_if_exists(&base);
        let keys_dir = base.join("keys");
        let src_dir = base.join("src_core_cv");
        let packs_dir = base.join("packs");
        let install_root = base.join("installed");
        fs::create_dir_all(&src_dir).unwrap();
        fs::write(src_dir.join("mobilenetv4_docseg_320.onnx"), b"DOCSEG").unwrap();
        fs::write(src_dir.join("uvdoc_crease_65x45.onnx"), b"UVDOC").unwrap();

        cmd_keygen(&keys_dir).unwrap();
        let keys_dir_2 = base.join("keys_2");
        cmd_keygen(&keys_dir_2).unwrap();
        assert_ne!(
            fs::read(keys_dir.join("pack-signing.seed.hex")).unwrap(),
            fs::read(keys_dir_2.join("pack-signing.seed.hex")).unwrap(),
            "keygen must generate distinct OS-random seeds, never a hardcoded constant"
        );
        cmd_pack(
            "core-cv",
            &keys_dir.join("pack-signing.seed.hex"),
            &src_dir,
            &packs_dir.join("core-cv.tar.zst"),
            &packs_dir.join("core-cv.manifest.json"),
        )
        .unwrap();

        let manifest: PackInstallDescriptor =
            serde_json::from_slice(&fs::read(packs_dir.join("core-cv.manifest.json")).unwrap())
                .unwrap();
        assert!(matches!(
            manifest.signature,
            PackSignature::MinisignSha256 { .. }
        ));

        let catalog_path = packs_dir.join("catalog.json");
        cmd_catalog(
            &packs_dir,
            &keys_dir.join("pack-verifying.pub"),
            "http://127.0.0.1:18765",
            &catalog_path,
        )
        .unwrap();

        let catalog: PackCatalogDocument =
            serde_json::from_slice(&fs::read(&catalog_path).unwrap()).unwrap();
        assert_eq!(catalog.schema_version, 1);
        assert_eq!(catalog.packs.len(), 1);
        assert_eq!(catalog.packs[0].pack, ModelPackKind::CoreCvCleanRoom);

        cmd_install(
            &packs_dir.join("core-cv.manifest.json"),
            &packs_dir.join("core-cv.tar.zst"),
            &keys_dir.join("pack-verifying.pub"),
            &install_root,
        )
        .unwrap();
        assert!(
            install_root
                .join("core-cv/mobilenetv4_docseg_320.onnx")
                .is_file()
        );

        remove_dir_if_exists(&base);
    }

    #[test]
    fn cli_missing_flag_value_returns_err_without_panicking() {
        for args in [
            vec!["keygen", "--out-dir"],
            vec!["pack", "--kind"],
            vec!["pack", "--kind", "core-cv", "--seed"],
            vec!["install", "--manifest"],
            vec!["catalog", "--packs-dir"],
        ] {
            let err = run_cli(args.into_iter().map(str::to_owned)).unwrap_err();
            assert!(err.contains("missing value for"), "unexpected err: {err}");
        }
    }
}
