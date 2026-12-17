# SPDX-License-Identifier: MPL-2.0
"""Offline unit tests for `macrodoc_dev.{paths,blender,cli,qa}` helpers."""

from __future__ import annotations

import json
import plistlib
from pathlib import Path

import pytest
from PIL import Image

from macrodoc_dev.blender import scrubbed_blender_env
from macrodoc_dev.cli import main as cli_main
from macrodoc_dev.paths import cleanroom_data_dir, icon_data_dir, python_src_root, repo_root
from macrodoc_dev.qa.apple_audit import (
    parse_and_verify_sips_appicon,
    verify_ios_bundle_plist,
    write_icon_mockup_manifest,
)
from macrodoc_dev.qa.onnx_hydrate import convert_png_to_ppm
from macrodoc_dev.qa.verapdf_xml import validate_verapdf_xml


def test_canonical_paths_resolve() -> None:
    root = repo_root()
    assert (root / "Cargo.toml").is_file()
    assert (root / "flake.nix").is_file()
    assert (python_src_root() / "macrodoc_dev" / "cli.py").is_file()
    assert (cleanroom_data_dir() / "cc0_assets.sha256").is_file()
    assert (icon_data_dir() / "icon_assets.sha256").is_file()


def test_scrubbed_blender_env_strips_host_python(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    fake_home = str(tmp_path / "home")
    monkeypatch.setenv("PYTHONHOME", "/nix/store/bad-python")
    monkeypatch.setenv("PYTHONPATH", "/nix/store/bad-site-packages")
    monkeypatch.setenv("VIRTUAL_ENV", str(tmp_path / "venv"))
    monkeypatch.setenv("HOME", fake_home)
    env = scrubbed_blender_env()
    assert "PYTHONHOME" not in env
    assert "VIRTUAL_ENV" not in env
    assert env["PYTHONPATH"] == str(python_src_root())
    assert env["PYTHONNOUSERSITE"] == "1"
    assert env["PYTHONDONTWRITEBYTECODE"] == "1"
    assert env["HOME"] == str(repo_root() / ".direnv" / "cache" / "blender" / "home")


def test_verapdf_xml_validation(tmp_path: Path) -> None:
    ok_xml = tmp_path / "ok.xml"
    ok_xml.write_text(
        "<report><jobs><job>"
        '<validationReport isCompliant="true">'
        '<details failedRules="0" failedChecks="0"/>'
        "</validationReport>"
        "</job></jobs></report>",
        encoding="utf-8",
    )
    assert validate_verapdf_xml(ok_xml, expected_count=1) == 1

    with pytest.raises(ValueError, match="Expected 2"):
        validate_verapdf_xml(ok_xml, expected_count=2)

    bad_xml = tmp_path / "bad.xml"
    bad_xml.write_text(
        "<report><validationReport isCompliant='false'>"
        "<details failedRules='1' failedChecks='2'/>"
        "</validationReport></report>",
        encoding="utf-8",
    )
    with pytest.raises(ValueError, match="Non-compliant"):
        validate_verapdf_xml(bad_xml)

    dtd_xml = tmp_path / "dtd.xml"
    dtd_xml.write_text("<!DOCTYPE x><report/>", encoding="utf-8")
    with pytest.raises(ValueError, match="DTD/ENTITY"):
        validate_verapdf_xml(dtd_xml)


def test_apple_audit_bundle_and_icon_helpers(tmp_path: Path) -> None:
    app_dir = tmp_path / "Macrodoc.app"
    app_dir.mkdir()
    (app_dir / "Assets.car").write_bytes(b"CAR")
    privacy_payload = {
        "NSPrivacyTracking": False,
        "NSPrivacyTrackingDomains": [],
        "NSPrivacyCollectedDataTypes": [],
        "NSPrivacyAccessedAPITypes": [
            {
                "NSPrivacyAccessedAPIType": "NSPrivacyAccessedAPICategoryFileTimestamp",
                "NSPrivacyAccessedAPITypeReasons": ["C617.1"],
            }
        ],
    }
    (app_dir / "PrivacyInfo.xcprivacy").write_bytes(plistlib.dumps(privacy_payload))
    plist_path = app_dir / "Info.plist"
    payload = {
        "NSLocalNetworkUsageDescription": "Discover local model pack mirror",
        "CFBundleURLTypes": [{"CFBundleURLSchemes": ["macrodoc-packs"]}],
        "CFBundleIcons": {"CFBundlePrimaryIcon": {"CFBundleIconName": "AppIcon"}},
    }
    plist_path.write_bytes(plistlib.dumps(payload))

    verify_ios_bundle_plist(plist_path, bundle_ocr=False)

    (app_dir / "PrivacyInfo.xcprivacy").unlink()
    with pytest.raises(ValueError, match=r"PrivacyInfo\.xcprivacy"):
        verify_ios_bundle_plist(plist_path, bundle_ocr=False)
    (app_dir / "PrivacyInfo.xcprivacy").write_bytes(plistlib.dumps(privacy_payload))

    with pytest.raises(ValueError, match="missing bundled"):
        verify_ios_bundle_plist(plist_path, bundle_ocr=True)
    ocr_dir = app_dir / "ppocrv5-base"
    ocr_dir.mkdir()
    with pytest.raises(ValueError, match="unexpected ppocrv5-base"):
        verify_ios_bundle_plist(plist_path, bundle_ocr=False)
    for fname in (
        "ppocrv5_mobile_det.onnx",
        "ppocrv5_mobile_rec.onnx",
        "ppocrv5_keys.txt",
        "pp_doclayout_s.onnx",
        "ppocrv5-base-models.sha256",
    ):
        (ocr_dir / fname).write_bytes(b"MODEL")
    verify_ios_bundle_plist(plist_path, bundle_ocr=True)

    (app_dir / "core-cv").mkdir()
    with pytest.raises(ValueError, match="unexpected core-cv"):
        verify_ios_bundle_plist(plist_path, bundle_ocr=True)
    (app_dir / "core-cv").rmdir()

    (app_dir / "Assets.car").unlink()
    with pytest.raises(ValueError, match=r"Assets\.car"):
        verify_ios_bundle_plist(plist_path, bundle_ocr=True)

    valid_sips = "\n".join(
        [
            "  pixelWidth: 1024",
            "  pixelHeight: 1024",
            "  samplesPerPixel: 3",
            "  bitsPerSample: 8",
            "  hasAlpha: no",
            "  space: RGB",
            "  profile: sRGB IEC61966-2.1",
        ]
    )
    parse_and_verify_sips_appicon("AppIcon.png", valid_sips)
    with pytest.raises(ValueError, match="hasAlpha"):
        parse_and_verify_sips_appicon(
            "AppIcon.png", valid_sips.replace("hasAlpha: no", "hasAlpha: yes")
        )

    manifest_path = tmp_path / "manifest.json"
    icon_file = tmp_path / "AppIcon.png"
    icon_file.write_bytes(b"PNG")
    write_icon_mockup_manifest(icon_file, manifest_path)
    loaded = json.loads(manifest_path.read_text(encoding="utf-8"))
    assert len(loaded) == 1
    assert loaded[0]["id"] == "k1_putty_crt"
    assert loaded[0]["path"] == str(icon_file.resolve())


def test_convert_png_to_ppm(tmp_path: Path) -> None:
    src = tmp_path / "in.png"
    dst = tmp_path / "out.ppm"
    Image.new("RGB", (8, 6), color=(10, 20, 30)).save(src)
    convert_png_to_ppm(src, dst, width=4, height=3)
    raw = dst.read_bytes()
    header = b"P6\n4 3\n255\n"
    assert raw.startswith(header)
    assert len(raw) == len(header) + 4 * 3 * 3


def test_cli_help_dispatch() -> None:
    assert cli_main(["--help"]) == 0
    assert cli_main(["qa", "--help"]) == 0
