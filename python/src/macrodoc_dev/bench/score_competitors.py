#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Head-to-Head Competitor Scoring Rig & Synthetic Self-Test Gate."""

from __future__ import annotations

import argparse
import json
import shutil
import statistics
import subprocess
import tempfile
import xml.etree.ElementTree as ET
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from PIL import Image

from macrodoc_dev.bench.bench_metrics import (
    audit_critical_fields,
    compute_aspect_error_pct,
    compute_cer_wer,
    measure_baseline_rms_px,
    measure_slanted_edge_mtf50,
    median_and_p95,
)
from macrodoc_dev.bench.generate_printable_torture_pack import (
    find_bench_eval_bin,
    generate_torture_pack,
)
from macrodoc_dev.paths import repo_root as _canonical_repo_root

CONTENDERS = ("macrodoc", "genius_scan", "vflat_scan", "apple_notes")


def _parse_verapdf_xml(xml_text: str) -> ET.Element:
    if "<!DOCTYPE" in xml_text.upper() or "<!ENTITY" in xml_text.upper():
        raise ValueError("Refusing XML payload containing DOCTYPE or ENTITY declarations")
    return ET.fromstring(xml_text)  # noqa: S314  # local trusted verapdf stdout; DTD/ENTITY rejected above


def _is_verapdf_report_compliant(rep: ET.Element) -> bool:
    details = rep.find("details")
    return (
        rep.attrib.get("isCompliant") == "true"
        and details is not None
        and details.attrib.get("failedRules") == "0"
        and details.attrib.get("failedChecks") == "0"
    )


def _is_declared_pdfa_compliant(job: ET.Element) -> bool:
    """Ignores reports on other standards, such as PDF/UA, which veraPDF also checks if declared."""
    reports = [
        rep
        for rep in job.findall("validationReport")
        if rep.attrib.get("profileName", "").startswith("PDF/A")
    ]
    return bool(reports) and all(_is_verapdf_report_compliant(rep) for rep in reports)


def run_verapdf_batch(pdf_paths: list[Path]) -> dict[str, bool]:
    """Checks each PDF against the PDF/A flavour it declares; a file that declares none fails."""
    if not pdf_paths:
        return {}
    verapdf_bin = shutil.which("verapdf")
    if not verapdf_bin:
        raise RuntimeError("verapdf binary not found in PATH (run inside nix develop)")

    results: dict[str, bool] = {}
    # Batch in chunks of 32 to avoid command-line length issues on 120-doc runs
    for start in range(0, len(pdf_paths), 32):
        batch = pdf_paths[start : start + 32]
        proc = subprocess.run(
            [verapdf_bin, *[str(p) for p in batch]],
            capture_output=True,
            text=True,
            check=False,
        )
        try:
            root = _parse_verapdf_xml(proc.stdout)
            jobs = root.findall(".//job")
        except (ET.ParseError, ValueError):
            jobs = []

        if len(jobs) == len(batch):
            for pdf_p, job in zip(batch, jobs, strict=True):
                results[str(pdf_p)] = _is_declared_pdfa_compliant(job)
        else:
            # Fall back to per-file veraPDF so one malformed competitor PDF never masks others
            for pdf_p in batch:
                one = subprocess.run(
                    [verapdf_bin, str(pdf_p)],
                    capture_output=True,
                    text=True,
                    check=False,
                )
                ok = False
                try:
                    r_one = _parse_verapdf_xml(one.stdout)
                    job = r_one.find(".//job")
                    ok = job is not None and _is_declared_pdfa_compliant(job)
                except (ET.ParseError, ValueError):
                    ok = False
                results[str(pdf_p)] = ok
    return results


def _find_contender_pdf(contender_dir: Path, doc_id: str) -> Path | None:
    direct = contender_dir / f"{doc_id}.pdf"
    if direct.is_file():
        return direct
    matches = sorted(contender_dir.glob(f"{doc_id}*.pdf"))
    return matches[0] if matches else None


@dataclass
class _ContenderStats:
    kb_per_page_vals: list[float] = field(default_factory=list)
    pdftotext_cers: list[float] = field(default_factory=list)
    pdftotext_wers: list[float] = field(default_factory=list)
    visual_cers: list[float] = field(default_factory=list)
    visual_wers: list[float] = field(default_factory=list)
    baseline_rms_vals: list[float] = field(default_factory=list)
    aspect_err_vals: list[float] = field(default_factory=list)
    c8_mtf50_center: list[float] = field(default_factory=list)
    c8_mtf50_corner: list[float] = field(default_factory=list)
    poppler_errors: int = 0
    verapdf_passes: int = 0
    crit_verified: int = 0
    crit_hallucinated: int = 0
    crit_expected: int = 0
    barcodes_expected: int = 0
    barcodes_matched: int = 0
    bench_eval_status: str = "unavailable"


@dataclass(frozen=True)
class _EvalContext:
    contender: str
    pdftoppm_bin: str
    pdftotext_bin: str
    bench_eval_bin: Path | None
    models_dir: Path | None
    tmp_path: Path


def _measure_page1_geometry(
    page1_png: Path,
    gt: dict[str, Any],
    stats: _ContenderStats,
    doc_rec: dict[str, Any],
) -> None:
    with Image.open(page1_png) as im:
        aspect_err = compute_aspect_error_pct(
            im.width, im.height, float(gt["width_mm"]), float(gt["height_mm"])
        )
        stats.aspect_err_vals.append(aspect_err)
        rms_px = measure_baseline_rms_px(
            im,
            gt.get("baseline_anchors"),
            float(gt["width_mm"]),
            float(gt["height_mm"]),
        )
        doc_rec["aspect_error_pct"] = round(aspect_err, 4)
        if rms_px is not None:
            stats.baseline_rms_vals.append(rms_px)
            doc_rec["baseline_rms_px"] = round(rms_px, 4)
        else:
            doc_rec["baseline_rms_px"] = None

        if gt["category"] == "C8" and gt.get("mtf50_targets"):
            mtf_map: dict[str, float] = {}
            for target in gt["mtf50_targets"]:
                reg = str(target["region"])
                val = measure_slanted_edge_mtf50(im, target["roi_norm"])
                mtf_map[reg] = round(val, 4)
                if reg == "center":
                    stats.c8_mtf50_center.append(val)
                else:
                    stats.c8_mtf50_corner.append(val)
            doc_rec["c8_mtf50_cy_px"] = mtf_map


def _run_neutral_bench_eval(
    ctx: _EvalContext,
    page1_png: Path,
    gt: dict[str, Any],
    field_audit: dict[str, float | int],
    stats: _ContenderStats,
    doc_rec: dict[str, Any],
) -> None:
    doc_id = gt["doc_id"]
    gt_path = Path(gt["_gt_path"])
    stats.barcodes_expected += len(gt.get("barcodes", []))
    if ctx.bench_eval_bin is None:
        stats.crit_verified += int(field_audit["verified_count"])
        stats.crit_hallucinated += int(field_audit["hallucinated_count"])
        return

    eval_out = ctx.tmp_path / f"{ctx.contender}_{doc_id}_eval.json"
    cmd = [
        str(ctx.bench_eval_bin),
        "--image",
        str(page1_png),
        "--ground-truth",
        str(gt_path),
        "--out",
        str(eval_out),
    ]
    if ctx.models_dir is not None:
        cmd.extend(["--models-dir", str(ctx.models_dir)])
    ev = subprocess.run(cmd, capture_output=True, text=True, check=False)
    if ev.returncode != 0 or not eval_out.is_file():
        if "placeholder contract" in ev.stderr:
            stats.bench_eval_status = "placeholder_pending"
        stats.crit_verified += int(field_audit["verified_count"])
        stats.crit_hallucinated += int(field_audit["hallucinated_count"])
        return

    stats.bench_eval_status = "active"
    ev_data = json.loads(eval_out.read_text(encoding="utf-8"))
    bm = ev_data.get("barcode_match", {})
    matched_barcodes = int(bm.get("matched_count", 0))
    stats.barcodes_matched += matched_barcodes
    doc_rec["rxing_barcodes_matched"] = matched_barcodes

    if ev_data.get("ocr_backend") == "ort":
        vis_cer, vis_wer = compute_cer_wer(
            gt.get("utf8_transcript", ""), str(ev_data.get("ocr_text", ""))
        )
        stats.visual_cers.append(vis_cer)
        stats.visual_wers.append(vis_wer)
        doc_rec["visual_300dpi_cer"] = round(vis_cer, 6)
        doc_rec["visual_300dpi_wer"] = round(vis_wer, 6)
        cf = ev_data.get("critical_fields", {})
        stats.crit_verified += int(cf.get("matched_count", 0))
        stats.crit_hallucinated += int(cf.get("hallucinated_count", 0))
    else:
        stats.crit_verified += int(field_audit["verified_count"])
        stats.crit_hallucinated += int(field_audit["hallucinated_count"])


def _score_single_document(
    ctx: _EvalContext,
    gt: dict[str, Any],
    pdf_path: Path,
    verapdf_ok: bool,
    stats: _ContenderStats,
) -> dict[str, Any]:
    doc_id = gt["doc_id"]
    if verapdf_ok:
        stats.verapdf_passes += 1

    prefix = ctx.tmp_path / f"{ctx.contender}_{doc_id}"
    ppm = subprocess.run(
        [ctx.pdftoppm_bin, "-png", "-r", "300", str(pdf_path), str(prefix)],
        capture_output=True,
        text=True,
        check=False,
    )
    rendered = sorted(ctx.tmp_path.glob(f"{ctx.contender}_{doc_id}-*.png"))
    poppler_ok = ppm.returncode == 0 and not ppm.stderr.strip() and len(rendered) >= 1
    if not poppler_ok:
        stats.poppler_errors += 1

    page_count = max(1, len(rendered))
    kb_page = (pdf_path.stat().st_size / 1024.0) / page_count
    stats.kb_per_page_vals.append(kb_page)

    txt_proc = subprocess.run(
        [ctx.pdftotext_bin, str(pdf_path), "-"],
        capture_output=True,
        text=True,
        check=False,
    )
    extracted_txt = txt_proc.stdout if txt_proc.returncode == 0 else ""
    pt_cer, pt_wer = compute_cer_wer(gt.get("utf8_transcript", ""), extracted_txt)
    stats.pdftotext_cers.append(pt_cer)
    stats.pdftotext_wers.append(pt_wer)

    field_audit = audit_critical_fields(gt.get("critical_fields", []), extracted_txt)
    stats.crit_expected += int(field_audit["expected_count"])

    doc_rec: dict[str, Any] = {
        "doc_id": doc_id,
        "category": gt["category"],
        "pdf_bytes": pdf_path.stat().st_size,
        "pages": page_count,
        "kb_per_page": round(kb_page, 3),
        "verapdf_pass": verapdf_ok,
        "poppler_clean": poppler_ok,
        "pdftotext_cer": round(pt_cer, 6),
        "pdftotext_wer": round(pt_wer, 6),
    }

    if rendered:
        _measure_page1_geometry(rendered[0], gt, stats, doc_rec)
        _run_neutral_bench_eval(ctx, rendered[0], gt, field_audit, stats, doc_rec)
    return doc_rec


def score_contender(
    contender: str,
    contender_dir: Path,
    ground_truths: list[dict[str, Any]],
    bench_eval_bin: Path | None,
    models_dir: Path | None,
) -> dict[str, Any]:
    """Scores one contender directory against loaded ground_truth entries."""
    if not contender_dir.is_dir():
        return {"contender": contender, "status": "absent", "doc_count": 0}

    doc_pdf_pairs: list[tuple[dict[str, Any], Path]] = []
    missing_docs: list[str] = []
    for gt in ground_truths:
        pdf = _find_contender_pdf(contender_dir, gt["doc_id"])
        if pdf is None:
            missing_docs.append(gt["doc_id"])
        else:
            doc_pdf_pairs.append((gt, pdf))

    if not doc_pdf_pairs:
        return {
            "contender": contender,
            "status": "absent",
            "doc_count": 0,
            "missing_docs": missing_docs,
        }

    pdftoppm_bin = shutil.which("pdftoppm")
    pdftotext_bin = shutil.which("pdftotext")
    if not pdftoppm_bin or not pdftotext_bin:
        raise RuntimeError("pdftoppm and pdftotext must be in PATH (run inside nix develop)")

    verapdf_map = run_verapdf_batch([p for _, p in doc_pdf_pairs])
    stats = _ContenderStats()
    per_doc_results: list[dict[str, Any]] = []

    with tempfile.TemporaryDirectory() as tmpdir:
        ctx = _EvalContext(
            contender=contender,
            pdftoppm_bin=pdftoppm_bin,
            pdftotext_bin=pdftotext_bin,
            bench_eval_bin=bench_eval_bin,
            models_dir=models_dir,
            tmp_path=Path(tmpdir),
        )
        for gt, pdf_path in doc_pdf_pairs:
            verapdf_ok = bool(verapdf_map.get(str(pdf_path), False))
            per_doc_results.append(_score_single_document(ctx, gt, pdf_path, verapdf_ok, stats))

    kb_med, kb_p95 = median_and_p95(stats.kb_per_page_vals)
    denom_crit = stats.crit_verified + stats.crit_hallucinated
    crit_prec_pct = (stats.crit_verified / denom_crit * 100.0) if denom_crit > 0 else 100.0
    barcode_rate_pct = (
        (stats.barcodes_matched / stats.barcodes_expected * 100.0)
        if stats.barcodes_expected > 0 and stats.bench_eval_status == "active"
        else None
    )

    return {
        "contender": contender,
        "status": "scored",
        "doc_count": len(doc_pdf_pairs),
        "missing_docs": missing_docs,
        "verapdf_pass_rate_pct": round(stats.verapdf_passes / len(doc_pdf_pairs) * 100.0, 2),
        "poppler_error_count": stats.poppler_errors,
        "kb_per_page_median": round(kb_med, 2),
        "kb_per_page_p95": round(kb_p95, 2),
        "pdftotext_cer_mean": round(statistics.mean(stats.pdftotext_cers), 6),
        "pdftotext_wer_mean": round(statistics.mean(stats.pdftotext_wers), 6),
        "visual_300dpi_cer_mean": (
            round(statistics.mean(stats.visual_cers), 6) if stats.visual_cers else None
        ),
        "visual_300dpi_wer_mean": (
            round(statistics.mean(stats.visual_wers), 6) if stats.visual_wers else None
        ),
        "critical_digit_verified": stats.crit_verified,
        "critical_digit_expected": stats.crit_expected,
        "critical_digit_hallucinated": stats.crit_hallucinated,
        "critical_digit_precision_pct": round(crit_prec_pct, 2),
        "bench_eval_status": stats.bench_eval_status,
        "rxing_barcodes_expected": stats.barcodes_expected,
        "rxing_barcodes_matched": (
            stats.barcodes_matched if stats.bench_eval_status == "active" else None
        ),
        "rxing_barcode_rate_pct": (
            round(barcode_rate_pct, 2) if barcode_rate_pct is not None else None
        ),
        "baseline_rms_px_mean": (
            round(statistics.mean(stats.baseline_rms_vals), 4) if stats.baseline_rms_vals else None
        ),
        "aspect_error_pct_mean": (
            round(statistics.mean(stats.aspect_err_vals), 4) if stats.aspect_err_vals else 0.0
        ),
        "c8_mtf50_center_mean": (
            round(statistics.mean(stats.c8_mtf50_center), 4) if stats.c8_mtf50_center else None
        ),
        "c8_mtf50_corner_mean": (
            round(statistics.mean(stats.c8_mtf50_corner), 4) if stats.c8_mtf50_corner else None
        ),
        "documents": per_doc_results,
    }


def render_markdown_report(report: dict[str, Any]) -> str:
    lines = [
        "# Macrodoc Head-to-Head Competitor Benchmark Report",
        "",
        f"- **Run Directory:** `{report['run_dir']}`",
        f"- **Ground-Truth Documents:** `{report['ground_truth_count']}` (minimum required: `{report['min_docs']}`)",
        f"- **Mode:** `{report['mode']}`",
        "",
        "| Contender | Status | Docs | veraPDF | Poppler Errs | KB/pg (med / p95) | pdftotext CER / WER | Visual CER / WER | Crit Digit Prec | rxing Rate | Baseline RMS (px) | Aspect Err | C8 MTF50 (ctr / cor) |",
        "| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
    ]
    for name, c in report["contenders"].items():
        if c["status"] != "scored":
            lines.append(
                f"| `{name}` | `{c['status']}` | 0 | - | - | - | - | - | - | - | - | - | - |"
            )
            continue
        vis = (
            f"{c['visual_300dpi_cer_mean']:.4f} / {c['visual_300dpi_wer_mean']:.4f}"
            if c["visual_300dpi_cer_mean"] is not None
            else "n/a (ORT models absent)"
        )
        rx = (
            f"{c['rxing_barcode_rate_pct']:.2f}% ({c['rxing_barcodes_matched']}/{c['rxing_barcodes_expected']})"
            if c["rxing_barcode_rate_pct"] is not None
            else f"n/a ({c['bench_eval_status']})"
        )
        mtf = (
            f"{c['c8_mtf50_center_mean']:.3f} / {c['c8_mtf50_corner_mean']:.3f}"
            if c["c8_mtf50_center_mean"] is not None and c["c8_mtf50_corner_mean"] is not None
            else "n/a"
        )
        rms_str = (
            f"{c['baseline_rms_px_mean']:.3f}" if c["baseline_rms_px_mean"] is not None else "n/a"
        )
        lines.append(
            f"| `{name}` | `scored` | {c['doc_count']} | {c['verapdf_pass_rate_pct']:.1f}% | "
            f"{c['poppler_error_count']} | {c['kb_per_page_median']:.1f} / {c['kb_per_page_p95']:.1f} | "
            f"{c['pdftotext_cer_mean']:.4f} / {c['pdftotext_wer_mean']:.4f} | {vis} | "
            f"{c['critical_digit_precision_pct']:.2f}% | {rx} | {rms_str} | "
            f"{c['aspect_error_pct_mean']:.3f}% | {mtf} |"
        )
    lines.append("")
    return "\n".join(lines)


def score_run_dir(
    run_dir: Path,
    min_docs: int = 24,
    require_apple_notes: bool = False,
    models_dir: Path | None = None,
    out_json: Path | None = None,
    out_md: Path | None = None,
    mode: str = "physical",
) -> dict[str, Any]:
    gt_dir = run_dir / "ground_truth"
    if not gt_dir.is_dir():
        raise FileNotFoundError(f"Missing ground_truth directory: {gt_dir}")

    gt_paths = sorted(gt_dir.glob("*.json"))
    if len(gt_paths) < min_docs:
        raise ValueError(
            f"Expected >= {min_docs} ground_truth JSON files in {gt_dir}, found {len(gt_paths)}"
        )

    ground_truths: list[dict[str, Any]] = []
    for p in gt_paths:
        obj = json.loads(p.read_text(encoding="utf-8"))
        obj["_gt_path"] = str(p)
        ground_truths.append(obj)

    bench_eval_bin = find_bench_eval_bin(_canonical_repo_root())

    contender_reports: dict[str, Any] = {}
    for name in CONTENDERS:
        res = score_contender(name, run_dir / name, ground_truths, bench_eval_bin, models_dir)
        if name == "apple_notes" and require_apple_notes and res["status"] != "scored":
            raise RuntimeError("--require-apple-notes set, but apple_notes/ PDFs are missing")
        contender_reports[name] = res

    if contender_reports["macrodoc"]["status"] != "scored":
        raise RuntimeError(f"Missing macrodoc/ PDFs in {run_dir / 'macrodoc'}")

    report = {
        "mode": mode,
        "run_dir": str(run_dir),
        "ground_truth_count": len(ground_truths),
        "min_docs": min_docs,
        "contenders": contender_reports,
    }
    json_dest = out_json or (run_dir / "benchmark_report.json")
    md_dest = out_md or (run_dir / "benchmark_report.md")
    json_dest.parent.mkdir(parents=True, exist_ok=True)
    md_dest.parent.mkdir(parents=True, exist_ok=True)
    json_dest.write_text(json.dumps(report, indent=2), encoding="utf-8")
    md_dest.write_text(render_markdown_report(report), encoding="utf-8")
    return report


def _require(condition: bool, message: str) -> None:
    if not condition:
        raise RuntimeError(message)


def run_synthetic_self_test(
    self_test_dir: Path,
    models_dir: Path | None = None,
) -> dict[str, Any]:
    """Generates clean synthetic C1-C8 PDF/A-2b sheets under self_test_dir and verifies scoring math."""
    if self_test_dir.exists():
        shutil.rmtree(self_test_dir)
    corpus_dir = self_test_dir / "corpus"
    macrodoc_dir = self_test_dir / "macrodoc"
    gt_dir = self_test_dir / "ground_truth"
    macrodoc_dir.mkdir(parents=True, exist_ok=True)
    gt_dir.mkdir(parents=True, exist_ok=True)

    summary = generate_torture_pack(
        out_dir=corpus_dir,
        docs_per_category=3,
        verify_rxing=False,
        pdf_standard="a-2b",
    )
    for doc in summary["documents"]:
        doc_id = doc["doc_id"]
        shutil.copy2(corpus_dir / doc["pdf_path"], macrodoc_dir / f"{doc_id}.pdf")
        shutil.copy2(corpus_dir / doc["ground_truth_path"], gt_dir / f"{doc_id}.json")

    report = score_run_dir(
        run_dir=self_test_dir,
        min_docs=24,
        require_apple_notes=False,
        models_dir=models_dir,
        mode="synthetic-self-test",
    )

    mc = report["contenders"]["macrodoc"]
    _require(mc["doc_count"] == 24, f"Expected 24 docs, got {mc['doc_count']}")
    _require(
        mc["verapdf_pass_rate_pct"] == 100.0,
        f"veraPDF failed: {mc['verapdf_pass_rate_pct']}",
    )
    _require(mc["poppler_error_count"] == 0, f"Poppler errors: {mc['poppler_error_count']}")
    _require(
        mc["pdftotext_cer_mean"] <= 0.01, f"pdftotext CER too high: {mc['pdftotext_cer_mean']}"
    )
    _require(
        mc["critical_digit_precision_pct"] == 100.0,
        f"Digit precision: {mc['critical_digit_precision_pct']}",
    )
    _require(
        mc["aspect_error_pct_mean"] <= 0.1,
        f"Aspect error too high: {mc['aspect_error_pct_mean']}",
    )
    _require(
        mc["baseline_rms_px_mean"] is not None and mc["baseline_rms_px_mean"] <= 1.2,
        f"Baseline RMS too high: {mc['baseline_rms_px_mean']}",
    )
    _require(
        mc["c8_mtf50_center_mean"] is not None and mc["c8_mtf50_center_mean"] >= 0.33,
        f"C8 center MTF50 failed: {mc['c8_mtf50_center_mean']}",
    )
    _require(
        mc["c8_mtf50_corner_mean"] is not None and mc["c8_mtf50_corner_mean"] >= 0.27,
        f"C8 corner MTF50 failed: {mc['c8_mtf50_corner_mean']}",
    )
    if mc["bench_eval_status"] == "active":
        _require(
            mc["rxing_barcode_rate_pct"] == 100.0,
            f"Expected 100% rxing decode on synthetic self-test, got {mc['rxing_barcode_rate_pct']}%",
        )

    for absent in ("genius_scan", "vflat_scan", "apple_notes"):
        _require(
            report["contenders"][absent]["status"] == "absent",
            f"Expected contender {absent} absent, got {report['contenders'][absent]['status']}",
        )

    return report


def main() -> int:
    parser = argparse.ArgumentParser(description="Macrodoc Head-to-Head Competitor Scoring Rig")
    parser.add_argument(
        "--run-dir",
        type=Path,
        default=None,
        help="Run directory with ground_truth/ & contender subdirs",
    )
    parser.add_argument(
        "--min-docs", type=int, default=24, help="Minimum required documents (24 or 120)"
    )
    parser.add_argument("--require-apple-notes", action="store_true")
    parser.add_argument("--models-dir", type=Path, default=None)
    parser.add_argument("--out-json", type=Path, default=None)
    parser.add_argument("--out-md", type=Path, default=None)
    parser.add_argument(
        "--synthetic-self-test",
        action="store_true",
        help="Generate synthetic C1-C8 PDF/A-2b sheets under .direnv/benchmarks/self-test and verify exact scoring",
    )
    parser.add_argument(
        "--self-test-dir",
        type=Path,
        default=Path(".direnv/benchmarks/self-test"),
        help="Directory for --synthetic-self-test artifacts",
    )
    args = parser.parse_args()

    if args.synthetic_self_test:
        report = run_synthetic_self_test(args.self_test_dir, models_dir=args.models_dir)
        mc = report["contenders"]["macrodoc"]
        print(
            f"Synthetic self-test PASSED: {mc['doc_count']} docs, "
            f"veraPDF={mc['verapdf_pass_rate_pct']:.1f}%, "
            f"KB/pg={mc['kb_per_page_median']:.1f} (p95={mc['kb_per_page_p95']:.1f}), "
            f"CER={mc['pdftotext_cer_mean']:.4f}, "
            f"RMS={mc['baseline_rms_px_mean']:.3f}px, "
            f"MTF50={mc['c8_mtf50_center_mean']:.3f}/{mc['c8_mtf50_corner_mean']:.3f} cy/px, "
            f"rxing={mc['rxing_barcode_rate_pct']} ({mc['bench_eval_status']})"
        )
        return 0

    if args.run_dir is None:
        parser.error("Either --run-dir or --synthetic-self-test is required")

    report = score_run_dir(
        run_dir=args.run_dir,
        min_docs=args.min_docs,
        require_apple_notes=args.require_apple_notes,
        models_dir=args.models_dir,
        out_json=args.out_json,
        out_md=args.out_md,
    )
    print(f"Scored {report['ground_truth_count']} docs in {args.run_dir}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
