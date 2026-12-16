# SPDX-License-Identifier: MPL-2.0
"""Strict veraPDF ISO 19005-2 (PDF/A-2b) XML report validation."""

from __future__ import annotations

import argparse
import xml.etree.ElementTree as ET
from collections.abc import Sequence
from pathlib import Path


def validate_verapdf_xml(xml_path: Path, *, expected_count: int | None = None) -> int:
    """Validate that every `<validationReport>` in `xml_path` is strictly PDF/A-2b compliant."""
    raw = xml_path.read_text(encoding="utf-8")
    if "<!DOCTYPE" in raw or "<!ENTITY" in raw:
        raise ValueError(f"Refusing XML with DTD/ENTITY declarations: {xml_path}")
    root = ET.fromstring(raw)  # noqa: S314 - DTD/ENTITY rejected explicitly above
    reports = root.findall(".//validationReport")
    if not reports:
        raise ValueError(f"No <validationReport> elements found in {xml_path}")
    if expected_count is not None and len(reports) != expected_count:
        raise ValueError(
            f"Expected {expected_count} veraPDF validation reports, got {len(reports)}"
        )
    for rep in reports:
        if rep.attrib.get("isCompliant") != "true":
            raise ValueError(
                f"Non-compliant PDF/A-2b report: {ET.tostring(rep, encoding='unicode')}"
            )
        details = rep.find("details")
        if (
            details is None
            or details.attrib.get("failedRules") != "0"
            or details.attrib.get("failedChecks") != "0"
        ):
            raise ValueError(
                f"PDF/A-2b validation rule failure: {ET.tostring(rep, encoding='unicode')}"
            )
    return len(reports)


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Validate a veraPDF 2b XML report.")
    parser.add_argument("xml_path", type=Path, help="Path to veraPDF XML output")
    parser.add_argument(
        "--expected-count",
        type=int,
        default=None,
        help="Exact number of PDF validation reports expected",
    )
    args = parser.parse_args(list(argv) if argv is not None else None)
    try:
        count = validate_verapdf_xml(args.xml_path, expected_count=args.expected_count)
    except (OSError, ValueError, ET.ParseError) as exc:
        raise SystemExit(f"FAIL: {exc}") from exc
    if args.expected_count is not None:
        print(
            f"veraPDF 2b PASSED: {count}/{args.expected_count} compliant, "
            "0 failedRules, 0 failedChecks"
        )
    else:
        print(
            f"Live PDF/A-2b veraPDF validation PASSED: {count} compliant, "
            "0 failedRules, 0 failedChecks"
        )
    return 0
