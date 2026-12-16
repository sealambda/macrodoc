# SPDX-License-Identifier: MPL-2.0
"""iOS bundle `Info.plist` / `Assets.car` and K1 AppIcon metadata verification helpers."""

from __future__ import annotations

import argparse
import json
import plistlib
from collections.abc import Sequence
from pathlib import Path

EXPECTED_APPICON_METADATA: dict[str, str] = {
    "pixelWidth": "1024",
    "pixelHeight": "1024",
    "samplesPerPixel": "3",
    "bitsPerSample": "8",
    "hasAlpha": "no",
    "space": "RGB",
    "profile": "sRGB IEC61966-2.1",
}


def verify_privacy_manifest(manifest_path: Path) -> None:
    """Assert `PrivacyInfo.xcprivacy` exists, parses cleanly, and declares zero tracking."""
    if not manifest_path.is_file():
        raise ValueError(f"missing App Store PrivacyInfo.xcprivacy at {manifest_path}")
    with manifest_path.open("rb") as handle:
        data = plistlib.load(handle)
    if not isinstance(data, dict):
        raise TypeError(f"{manifest_path} did not decode to a plist dictionary")
    if data.get("NSPrivacyTracking") is not False:
        raise ValueError(f"{manifest_path} must set NSPrivacyTracking=false")
    if data.get("NSPrivacyTrackingDomains") != []:
        raise ValueError(f"{manifest_path} must declare empty NSPrivacyTrackingDomains")
    if data.get("NSPrivacyCollectedDataTypes") != []:
        raise ValueError(f"{manifest_path} must declare empty NSPrivacyCollectedDataTypes")
    api_types = data.get("NSPrivacyAccessedAPITypes")
    if not isinstance(api_types, list) or not api_types:
        raise ValueError(f"{manifest_path} must declare NSPrivacyAccessedAPITypes")


def _verify_core_cv_bundle(app_dir: Path, *, bundle_core_cv: bool) -> None:
    core_cv_dir = app_dir / "core-cv"
    if bundle_core_cv:
        for fname in (
            "mobilenetv4_docseg_320.onnx",
            "uvdoc_crease_65x45.onnx",
            "core-cv-models.sha256",
        ):
            if not (core_cv_dir / fname).is_file():
                raise ValueError(f"missing bundled {core_cv_dir / fname}")
    elif core_cv_dir.exists():
        raise ValueError(f"unexpected core-cv bundle in default build at {core_cv_dir}")


def _verify_ocr_bundle(app_dir: Path, *, bundle_ocr: bool) -> None:
    ocr_dir = app_dir / "ppocrv5-base"
    if bundle_ocr:
        for fname in (
            "ppocrv5_mobile_det.onnx",
            "ppocrv5_mobile_rec.onnx",
            "ppocrv5_keys.txt",
            "pp_doclayout_s.onnx",
            "ppocrv5-base-models.sha256",
        ):
            if not (ocr_dir / fname).is_file():
                raise ValueError(f"missing bundled {ocr_dir / fname}")
    elif ocr_dir.exists():
        raise ValueError(f"unexpected ppocrv5-base bundle when --bundle-ocr is off at {ocr_dir}")


def verify_ios_bundle_plist(
    plist_path: Path,
    *,
    bundle_core_cv: bool,
    bundle_ocr: bool = False,
) -> None:
    """Validate built iOS app `Info.plist`, `Assets.car`, `AppIcon`, and bundled model packs."""
    if not plist_path.is_file():
        raise ValueError(f"missing built Info.plist at {plist_path}")
    with plist_path.open("rb") as handle:
        data = plistlib.load(handle)
    if not isinstance(data, dict):
        raise TypeError(f"{plist_path} did not decode to a plist dictionary")
    desc = str(data.get("NSLocalNetworkUsageDescription", "")).strip()
    if not desc:
        raise ValueError(f"{plist_path} missing NSLocalNetworkUsageDescription")
    schemes: list[str] = []
    for entry in data.get("CFBundleURLTypes", []):
        if isinstance(entry, dict):
            schemes.extend(str(s) for s in entry.get("CFBundleURLSchemes", []))
    if "macrodoc-packs" not in schemes:
        raise ValueError(f"{plist_path} missing macrodoc-packs in CFBundleURLTypes (got {schemes})")
    app_dir = plist_path.parent
    if not (app_dir / "Assets.car").is_file():
        raise ValueError(f"{app_dir} missing compiled asset catalog Assets.car")
    primary_icon = data.get("CFBundleIcons", {}).get("CFBundlePrimaryIcon", {})
    icon_name = primary_icon.get("CFBundleIconName") if isinstance(primary_icon, dict) else None
    if icon_name != "AppIcon":
        raise ValueError(
            f"{plist_path} CFBundleIcons.CFBundlePrimaryIcon.CFBundleIconName="
            f"{icon_name!r} (expected 'AppIcon')"
        )
    verify_privacy_manifest(app_dir / "PrivacyInfo.xcprivacy")
    share_ext_dir = app_dir / "PlugIns" / "MacrodocShareExt.appex"
    if share_ext_dir.is_dir():
        verify_privacy_manifest(share_ext_dir / "PrivacyInfo.xcprivacy")
    _verify_core_cv_bundle(app_dir, bundle_core_cv=bundle_core_cv)
    _verify_ocr_bundle(app_dir, bundle_ocr=bundle_ocr)


def parse_and_verify_sips_appicon(png_path: str, sips_output: str) -> None:
    """Assert `sips` reports opaque 1024x1024 8-bit RGB sRGB IEC61966-2.1."""
    parsed: dict[str, str] = {}
    for line in sips_output.splitlines():
        if ":" in line:
            key, val = line.split(":", 1)
            parsed[key.strip()] = val.strip()
    errors = [
        f"{k}={parsed.get(k)!r} (expected {v!r})"
        for k, v in EXPECTED_APPICON_METADATA.items()
        if parsed.get(k) != v
    ]
    if errors:
        raise ValueError(f"{png_path} failed AppIcon metadata check: {', '.join(errors)}")


def write_icon_mockup_manifest(icon_path: Path, out_json: Path) -> None:
    """Write the JSON manifest consumed by `scripts/icon/render_ios_keycap_mockups.swift`."""
    manifest = [
        {
            "id": "k1_putty_crt",
            "title": "Macrodoc K1 — Putty CRT Window Keycap",
            "subtitle": "Cycles Metal 4K PBR · WCAG 2.2 AAA · 1024x1024 sRGB",
            "path": str(icon_path.resolve()),
        }
    ]
    out_json.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")


def main_ios_bundles(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Verify built iOS Info.plist and bundle assets.")
    parser.add_argument("plists", nargs="+", type=Path)
    parser.add_argument("--bundle-core-cv", action="store_true")
    parser.add_argument("--bundle-ocr", action="store_true")
    args = parser.parse_args(list(argv) if argv is not None else None)
    try:
        for plist in args.plists:
            verify_ios_bundle_plist(
                plist,
                bundle_core_cv=args.bundle_core_cv,
                bundle_ocr=args.bundle_ocr,
            )
            print(
                f"Info.plist OK: {plist} (NSLocalNetworkUsageDescription + macrodoc-packs + "
                f"Assets.car + CFBundleIcons=AppIcon + PrivacyInfo.xcprivacy, "
                f"bundle_core_cv={int(args.bundle_core_cv)}, bundle_ocr={int(args.bundle_ocr)})"
            )
    except (OSError, TypeError, ValueError) as exc:
        raise SystemExit(f"FAIL: {exc}") from exc
    return 0


def main_icon_meta(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Validate sips metadata for AppIcon.png.")
    parser.add_argument("png_path")
    parser.add_argument("sips_output")
    args = parser.parse_args(list(argv) if argv is not None else None)
    try:
        parse_and_verify_sips_appicon(args.png_path, args.sips_output)
    except ValueError as exc:
        raise SystemExit(f"FAIL: {exc}") from exc
    print(f"Metadata OK: {args.png_path} (1024x1024, RGB 8-bit opaque, sRGB IEC61966-2.1)")
    return 0


def main_icon_manifest(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Write iOS icon mockup manifest JSON.")
    parser.add_argument("icon_path", type=Path)
    parser.add_argument("out_json", type=Path)
    args = parser.parse_args(list(argv) if argv is not None else None)
    write_icon_mockup_manifest(args.icon_path, args.out_json)
    return 0
