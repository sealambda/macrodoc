#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Phase 0 Golden-Corpus Benchmark & PDF/A-2b / Poppler / Anti-Hallucination Gate Runner."""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET
from pathlib import Path


def _parse_verapdf_xml(xml_text: str) -> ET.Element:
    if "<!DOCTYPE" in xml_text.upper() or "<!ENTITY" in xml_text.upper():
        raise ValueError("Refusing XML payload containing DOCTYPE or ENTITY declarations")
    return ET.fromstring(xml_text)  # noqa: S314  # local trusted verapdf stdout; DTD/ENTITY rejected above


def verify_verapdf_and_poppler(pdf_paths: list[Path]) -> None:
    if not pdf_paths:
        raise RuntimeError("No PDF outputs found to validate")

    verapdf_cmd = ["verapdf", "--flavour", "2b", *[str(p) for p in pdf_paths]]
    vp = subprocess.run(verapdf_cmd, capture_output=True, text=True, check=False)
    if vp.returncode != 0:
        raise RuntimeError(f"verapdf failed (rc={vp.returncode}): {vp.stderr}\n{vp.stdout}")

    root = _parse_verapdf_xml(vp.stdout)
    reports = root.findall(".//validationReport")
    if len(reports) != len(pdf_paths):
        raise RuntimeError(f"Expected {len(pdf_paths)} veraPDF reports, got {len(reports)}")
    for rep in reports:
        if rep.attrib.get("isCompliant") != "true":
            raise RuntimeError(
                f"Non-compliant PDF/A-2b document: {ET.tostring(rep, encoding='unicode')}"
            )
        details = rep.find("details")
        if (
            details is None
            or details.attrib.get("failedRules") != "0"
            or details.attrib.get("failedChecks") != "0"
        ):
            raise RuntimeError(f"PDF/A-2b rule failure: {ET.tostring(rep, encoding='unicode')}")

    with tempfile.TemporaryDirectory() as tmpdir:
        for idx, pdf in enumerate(pdf_paths):
            prefix = Path(tmpdir) / f"page_{idx}"
            pp = subprocess.run(
                ["pdftoppm", "-png", "-r", "150", str(pdf), str(prefix)],
                capture_output=True,
                text=True,
                check=False,
            )
            if pp.returncode != 0 or pp.stderr.strip():
                raise RuntimeError(
                    f"Poppler pdftoppm error on {pdf} (rc={pp.returncode}): {pp.stderr}"
                )
            pngs = list(Path(tmpdir).glob(f"page_{idx}-*.png"))
            if not pngs or pngs[0].stat().st_size == 0:
                raise RuntimeError(f"Poppler produced empty PNG output for {pdf}")


def _validate_synthetic_report(data: dict) -> tuple[list[Path] | None, str | None]:
    checks = (
        (
            data.get("category_count") != 8,
            f"Expected 8 C1-C8 categories, got {data.get('category_count')}",
        ),
        (
            not data.get("all_jbig2_xor_zero"),
            "JBIG2 Segment Type 39 decoded ^ input == 0 gate failed",
        ),
        (
            float(data.get("critical_digit_precision_pct", 0.0)) < 100.0,
            f"Critical digit precision {data.get('critical_digit_precision_pct')}% < 100.00%",
        ),
        (
            int(data.get("max_dirty_rss_bytes", 1 << 60))
            > int(data.get("dirty_rss_ceiling_bytes", 0)),
            "Estimated dirty RSS exceeded ceiling",
        ),
        (
            int(data.get("barcode_parity_ok_count", 0)) < 2,
            "Expected >= 2 decoded synthetic barcodes across C2/C7",
        ),
    )
    for failed, msg in checks:
        if failed:
            return None, msg

    pdf_paths: list[Path] = []
    for item in data["results"]:
        if float(item["min_det_j"]) < 0.15 or not bool(item["boundary_simple"]):
            return None, f"Meisters-Olech univalence gate failed on {item['category']}"
        if int(item["critical_digits_hallucinated"]) != 0:
            return None, f"Non-zero digit hallucinations in {item['category']}"
        pdf_paths.append(Path(item["pdf_path"]))
    return pdf_paths, None


def run_synthetic(report_path: Path) -> int:
    if not report_path.exists():
        print(f"ERROR: Synthetic benchmark report missing: {report_path}", file=sys.stderr)
        return 1

    data = json.loads(report_path.read_text(encoding="utf-8"))
    pdf_paths, err = _validate_synthetic_report(data)
    if err is not None or pdf_paths is None:
        print(f"ERROR: {err}", file=sys.stderr)
        return 1

    verify_verapdf_and_poppler(pdf_paths)
    print(
        f"Synthetic pipeline gate PASSED: {len(pdf_paths)}/8 C1-C8 PDFs veraPDF 2b + Poppler clean, "
        f"digit_precision={data['critical_digit_precision_pct']:.2f}%, "
        f"barcodes={data['barcode_parity_ok_count']}, "
        f"max_rss={data['max_dirty_rss_bytes'] // (1024 * 1024)} MiB"
    )
    return 0


def run_physical(corpus_dir: Path | None) -> int:
    if corpus_dir is None or not corpus_dir.exists():
        print(
            "PHYSICAL HARDWARE GATE BLOCKED: physical copy-stand corpus directory missing. "
            "Requires 120 physical C1-C8 documents captured on iPhone Pro (iOS 27+) & Pixel flagship (Android 17+).",
            file=sys.stderr,
        )
        return 2
    pdfs = sorted(corpus_dir.glob("**/*.pdf"))
    if len(pdfs) < 120:
        print(
            f"PHYSICAL HARDWARE GATE BLOCKED: found {len(pdfs)} PDFs in {corpus_dir}; >= 120 C1-C8 captures required.",
            file=sys.stderr,
        )
        return 2
    verify_verapdf_and_poppler(pdfs)
    print(f"Physical corpus PDF/A-2b + Poppler check PASSED for {len(pdfs)} captures.")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Run Macrodoc Phase 0 benchmark validation")
    parser.add_argument("--mode", choices=["synthetic", "physical"], default="synthetic")
    parser.add_argument("--report", type=Path, default=Path("target/pipeline-bench/report.json"))
    parser.add_argument("--corpus-dir", type=Path, default=None)
    args = parser.parse_args()
    if args.mode == "synthetic":
        return run_synthetic(args.report)
    return run_physical(args.corpus_dir)


if __name__ == "__main__":
    raise SystemExit(main())
