#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Fetch and SHA-256-verify the 5 CC0-1.0 PBR/HDRI assets used to render the Macrodoc K1 icon."""

from __future__ import annotations

import argparse
import hashlib
import json
import shutil
import subprocess
import tempfile
import zipfile
from dataclasses import dataclass
from pathlib import Path

from macrodoc_dev.paths import icon_data_dir, repo_root

ICON_DATA_DIR = icon_data_dir()
PROVENANCE_PATH = ICON_DATA_DIR / "icon_provenance.json"
SHA256_PATH = ICON_DATA_DIR / "icon_assets.sha256"
USER_AGENT = "Macrodoc-Icon-Asset-Fetcher/1.0"


@dataclass(frozen=True)
class RuntimeFileSpec:
    relpath: str
    sha256: str
    size_bytes: int


@dataclass(frozen=True)
class AssetSpec:
    asset_id: str
    pack: str
    kind: str
    source: str
    spdx: str
    api_url: str
    runtime_files: tuple[RuntimeFileSpec, ...]
    direct_url: str | None = None
    attribute: str | None = None
    extract_dir: str | None = None
    archive_sha256: str | None = None


def default_repo_root() -> Path:
    return repo_root()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        while chunk := handle.read(1 << 20):
            digest.update(chunk)
    return digest.hexdigest()


def parse_sha256_manifest(path: Path) -> dict[str, str]:
    entries: dict[str, str] = {}
    for raw_line in path.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split(None, 1)
        if len(parts) != 2 or len(parts[0]) != 64:
            raise ValueError(f"Malformed SHA-256 manifest entry in {path}: {raw_line!r}")
        entries[parts[1].strip()] = parts[0].lower()
    return entries


def _require_str(mapping: dict[str, object], key: str, context: str) -> str:
    value = mapping.get(key)
    if not isinstance(value, str) or not value:
        raise ValueError(f"Missing or invalid string field {key!r} in {context}")
    return value


def _optional_str(mapping: dict[str, object], key: str) -> str | None:
    value = mapping.get(key)
    return value if isinstance(value, str) and value else None


def _parse_runtime_file(raw: object, context: str) -> RuntimeFileSpec:
    if not isinstance(raw, dict):
        raise TypeError(f"Malformed runtime_files entry in {context}: {raw!r}")
    size_raw = raw.get("bytes")
    if not isinstance(size_raw, int) or size_raw <= 0:
        raise ValueError(f"Invalid byte size in {context}: {raw!r}")
    return RuntimeFileSpec(
        relpath=_require_str(raw, "relpath", context),
        sha256=_require_str(raw, "sha256", context).lower(),
        size_bytes=size_raw,
    )


def load_provenance(path: Path) -> list[AssetSpec]:
    data = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(data, dict):
        raise TypeError(f"Provenance manifest {path} must be a JSON object")
    raw_assets = data.get("assets")
    if not isinstance(raw_assets, list) or not raw_assets:
        raise ValueError(f"Provenance manifest {path} contains no assets")

    assets: list[AssetSpec] = []
    for raw_item in raw_assets:
        if not isinstance(raw_item, dict):
            raise TypeError(f"Malformed icon asset entry in {path}: {raw_item!r}")
        spdx = _require_str(raw_item, "spdx", str(path))
        if spdx != "CC0-1.0":
            raise ValueError(f"Non-CC0-1.0 icon asset entry rejected: {raw_item!r}")
        asset_id = _require_str(raw_item, "id", str(path))
        raw_files = raw_item.get("runtime_files")
        if not isinstance(raw_files, list) or not raw_files:
            raise ValueError(f"Asset {asset_id!r} missing runtime_files")
        runtime_files = tuple(_parse_runtime_file(entry, asset_id) for entry in raw_files)
        assets.append(
            AssetSpec(
                asset_id=asset_id,
                pack=_require_str(raw_item, "pack", asset_id),
                kind=_require_str(raw_item, "kind", asset_id),
                source=_require_str(raw_item, "source", asset_id),
                spdx=spdx,
                api_url=_require_str(raw_item, "api_url", asset_id),
                runtime_files=runtime_files,
                direct_url=_optional_str(raw_item, "direct_url"),
                attribute=_optional_str(raw_item, "attribute"),
                extract_dir=_optional_str(raw_item, "extract_dir"),
                archive_sha256=_optional_str(raw_item, "archive_sha256"),
            )
        )
    return assets


def _validate_manifest_consistency(
    assets: list[AssetSpec], sha_map: dict[str, str]
) -> dict[str, RuntimeFileSpec]:
    runtime_by_rel: dict[str, RuntimeFileSpec] = {}
    for asset in assets:
        for rf in asset.runtime_files:
            expected = sha_map.get(rf.relpath)
            if expected is None:
                raise ValueError(f"Runtime file missing from {SHA256_PATH.name}: {rf.relpath}")
            if expected != rf.sha256:
                raise ValueError(
                    f"SHA-256 mismatch between provenance and {SHA256_PATH.name} for {rf.relpath}"
                )
            runtime_by_rel[rf.relpath] = rf
    extra = sorted(set(sha_map) - set(runtime_by_rel))
    if extra:
        raise ValueError(f"Extra entries in {SHA256_PATH.name} absent from provenance: {extra}")
    return runtime_by_rel


def _curl_json(url: str) -> dict[str, object]:
    res = subprocess.run(
        [
            "curl",
            "-fsSL",
            "--retry",
            "3",
            "--connect-timeout",
            "20",
            "--max-time",
            "45",
            "-A",
            USER_AGENT,
            url,
        ],
        capture_output=True,
        text=True,
        check=True,
    )
    parsed = json.loads(res.stdout)
    if not isinstance(parsed, dict):
        raise TypeError(f"Unexpected non-object JSON payload from {url}")
    return parsed


def _curl_download(url: str, dest: Path) -> None:
    dest.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=dest.parent, prefix=".dl-", delete=False) as tmp:
        tmp_path = Path(tmp.name)
    try:
        subprocess.run(
            [
                "curl",
                "-fsSL",
                "--retry",
                "3",
                "--connect-timeout",
                "20",
                "--max-time",
                "300",
                "-A",
                USER_AGENT,
                "-o",
                str(tmp_path),
                url,
            ],
            check=True,
        )
        tmp_path.replace(dest)
    except BaseException:
        tmp_path.unlink(missing_ok=True)
        raise


def _nested_get(root: object, *keys: str) -> object:
    curr = root
    for key in keys:
        if not isinstance(curr, dict):
            return None
        curr = curr.get(key)
    return curr


def _resolve_ambientcg_zip_url(api_url: str, attribute: str) -> str:
    payload = _curl_json(api_url)
    found = payload.get("foundAssets")
    if not isinstance(found, list) or not found:
        raise RuntimeError(f"ambientCG API returned no assets for {api_url}")
    downloads = _nested_get(
        found[0],
        "downloadFolders",
        "default",
        "downloadFiletypeCategories",
        "zip",
        "downloads",
    )
    if isinstance(downloads, list):
        for entry in downloads:
            if isinstance(entry, dict) and entry.get("attribute") == attribute:
                link = entry.get("downloadLink")
                if isinstance(link, str) and link.startswith("https://"):
                    return link
    raise RuntimeError(f"ambientCG API missing {attribute} zip download for {api_url}")


def _resolve_polyhaven_exr_url(asset: AssetSpec) -> str:
    if asset.direct_url and asset.direct_url.startswith("https://"):
        return asset.direct_url
    payload = _curl_json(asset.api_url)
    exr_url = _nested_get(payload, "hdri", "4k", "exr", "url")
    if isinstance(exr_url, str) and exr_url.startswith("https://"):
        return exr_url
    raise RuntimeError(f"Poly Haven API missing 4k EXR download for {asset.asset_id}")


def _safe_extract_zip(zip_path: Path, dest_dir: Path) -> None:
    dest_dir.mkdir(parents=True, exist_ok=True)
    resolved_dest = dest_dir.resolve()
    with zipfile.ZipFile(zip_path, "r") as archive:
        for member in archive.infolist():
            if member.is_dir():
                continue
            member_path = Path(member.filename)
            if member_path.is_absolute() or ".." in member_path.parts:
                raise ValueError(f"Unsafe zip path rejected: {member.filename!r}")
            target = (resolved_dest / member_path).resolve()
            if not target.is_relative_to(resolved_dest):
                raise ValueError(f"Zip traversal outside destination rejected: {member.filename!r}")
            target.parent.mkdir(parents=True, exist_ok=True)
            with archive.open(member, "r") as src, target.open("wb") as dst:
                shutil.copyfileobj(src, dst)


def _runtime_files_verified(assets_dir: Path, runtime_files: tuple[RuntimeFileSpec, ...]) -> bool:
    for rf in runtime_files:
        path = assets_dir / rf.relpath
        if not path.is_file() or sha256_file(path) != rf.sha256:
            return False
    return True


def _fetch_ambientcg_asset(assets_dir: Path, asset: AssetSpec, *, keep_archives: bool) -> None:
    if not asset.attribute or not asset.extract_dir:
        raise ValueError(f"ambientCG asset {asset.asset_id!r} missing attribute or extract_dir")
    url = _resolve_ambientcg_zip_url(asset.api_url, asset.attribute)
    zip_path = assets_dir / "pbr" / f"{asset.pack}.zip"
    print(f"  [fetch] {asset.pack} <- {url}")
    _curl_download(url, zip_path)
    actual_zip_sha = sha256_file(zip_path)
    if asset.archive_sha256 and actual_zip_sha != asset.archive_sha256.lower():
        zip_path.unlink(missing_ok=True)
        raise RuntimeError(
            f"Archive SHA-256 mismatch for {asset.pack}: "
            f"expected {asset.archive_sha256}, got {actual_zip_sha}"
        )
    _safe_extract_zip(zip_path, assets_dir / asset.extract_dir)
    if not keep_archives:
        zip_path.unlink(missing_ok=True)


def _fetch_asset(assets_dir: Path, asset: AssetSpec, *, keep_archives: bool) -> None:
    if _runtime_files_verified(assets_dir, asset.runtime_files):
        print(f"  [verified] {asset.pack} ({len(asset.runtime_files)} runtime file(s))")
        return

    if asset.kind == "ambientcg_pbr_zip":
        _fetch_ambientcg_asset(assets_dir, asset, keep_archives=keep_archives)
    elif asset.kind == "polyhaven_hdri_exr":
        url = _resolve_polyhaven_exr_url(asset)
        target = assets_dir / asset.runtime_files[0].relpath
        print(f"  [fetch] {asset.pack} <- {url}")
        _curl_download(url, target)
    else:
        raise ValueError(f"Unsupported asset kind: {asset.kind!r}")


def verify_all(assets_dir: Path, runtime_by_rel: dict[str, RuntimeFileSpec]) -> None:
    failures: list[str] = []
    for rel, spec in sorted(runtime_by_rel.items()):
        path = assets_dir / rel
        if not path.is_file():
            failures.append(f"missing {rel}")
            continue
        actual = sha256_file(path)
        if actual != spec.sha256:
            failures.append(f"sha256 mismatch for {rel}: expected {spec.sha256}, got {actual}")
    if failures:
        detail = "\n  ".join(failures)
        raise SystemExit(
            f"FAIL: icon CC0 asset verification failed under {assets_dir}:\n  {detail}"
        )
    print(f"Verified all {len(runtime_by_rel)} CC0-1.0 icon runtime files in {assets_dir}")


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Fetch and SHA-256-verify the 5 CC0-1.0 PBR/HDRI assets for the K1 app icon."
    )
    parser.add_argument(
        "--assets-dir",
        type=Path,
        default=default_repo_root() / ".direnv" / "datasets" / "cc0-assets" / "icon-assets",
        help="Target cache directory under .direnv/datasets/cc0-assets/icon-assets",
    )
    parser.add_argument(
        "--verify-only",
        action="store_true",
        help="Offline mode: verify cached runtime assets against icon_assets.sha256 only.",
    )
    parser.add_argument(
        "--keep-archives",
        action="store_true",
        help="Retain downloaded ambientCG .zip archives after verified extraction.",
    )
    args = parser.parse_args()

    assets = load_provenance(PROVENANCE_PATH)
    sha_map = parse_sha256_manifest(SHA256_PATH)
    runtime_by_rel = _validate_manifest_consistency(assets, sha_map)

    if not args.verify_only:
        args.assets_dir.mkdir(parents=True, exist_ok=True)
        for asset in assets:
            _fetch_asset(args.assets_dir, asset, keep_archives=args.keep_archives)

    verify_all(args.assets_dir, runtime_by_rel)


if __name__ == "__main__":
    main()
