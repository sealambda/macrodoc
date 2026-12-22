#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Printable Clean-Room Torture Pack Generator (C1-C8).

Generates 24 (--docs-per-category 3) or 120 (--docs-per-category 15) clean-room
Typst sheets across categories C1-C8 using strictly Nix-verified Typst fonts,
compiles PDFs, renders 300 DPI PNGs via pdftoppm, writes per-doc ground_truth.json,
and self-validates barcodes via macrodoc-bench-eval when available.
"""

from __future__ import annotations

import argparse
import json
import os
import random
import shutil
import subprocess
import tempfile
from dataclasses import dataclass
from pathlib import Path

from macrodoc_dev.bench.barcode_svg import (
    encode_barcode_svg,
    make_ean13,
    make_iban,
    make_icao_td3_mrz,
    make_itf14,
)
from macrodoc_dev.paths import repo_root as _canonical_repo_root

REQUIRED_TYPST_FONTS = (
    "New Computer Modern",
    "Libertinus Serif",
    "DejaVu Sans Mono",
)

CATEGORIES = ("C1", "C2", "C3", "C4", "C5", "C6", "C7", "C8")

# ITF has no mandatory checksum, so macrodoc-bench-eval accepts it only when 3 of the 5 scan bands
# of a page tile agree. Shorter bars cross too few bands on an A4 sheet.
ITF_HEIGHT_MM = 47


@dataclass
class DocSpec:
    doc_id: str
    category: str
    title: str
    width_mm: float
    height_mm: float
    typ_source: str
    svgs: dict[str, str]
    utf8_transcript: str
    critical_fields: list[dict]
    barcodes: list[dict[str, str]]
    baseline_anchors: list[dict[str, float | str]]
    mtf50_targets: list[dict]


def verify_nix_typst_fonts(typst_bin: str) -> list[str]:
    """Verifies only Nix-bundled Typst fonts are required and present."""
    res = subprocess.run(
        [typst_bin, "fonts", "--ignore-system-fonts"],
        capture_output=True,
        text=True,
        check=False,
    )
    if res.returncode != 0:
        raise RuntimeError(f"typst fonts failed: {res.stderr}")
    available = {line.strip() for line in res.stdout.splitlines() if line.strip()}
    missing = [f for f in REQUIRED_TYPST_FONTS if f not in available]
    if missing:
        raise RuntimeError(
            f"Required clean-room Typst fonts missing in Nix closure: {missing}; found: {sorted(available)}"
        )
    return sorted(available)


def find_bench_eval_bin(repo_root: Path) -> Path | None:
    """Finds macrodoc-bench-eval binary in target/release, target/debug, or PATH."""
    for rel in (
        repo_root / "target" / "release" / "macrodoc-bench-eval",
        repo_root / "target" / "debug" / "macrodoc-bench-eval",
    ):
        if rel.is_file() and os.access(rel, os.X_OK):
            return rel
    in_path = shutil.which("macrodoc-bench-eval")
    return Path(in_path) if in_path else None


def _slanted_edge_svg(dark_left: bool = True) -> str:
    """Builds a crisp ISO 12233 5.71-degree (1:10 slope) slanted-edge SVG target."""
    w, h = 200.0, 200.0
    dx = 10.0  # 200 / 20 = 10 px horizontal shift over 200 px height (~2.86..5.71 deg)
    x_top = 100.0 - dx
    x_bot = 100.0 + dx
    if dark_left:
        poly = f"0,0 {x_top:.1f},0 {x_bot:.1f},{h:.1f} 0,{h:.1f}"
    else:
        poly = f"{x_top:.1f},0 {w:.1f},0 {w:.1f},{h:.1f} {x_bot:.1f},{h:.1f}"
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{w:.0f}" height="{h:.0f}" '
        f'viewBox="0 0 {w:.0f} {h:.0f}">\n'
        f'  <rect width="{w:.0f}" height="{h:.0f}" fill="#FFFFFF"/>\n'
        f'  <polygon points="{poly}" fill="#0A0A0A"/>\n'
        f'  <rect x="0.5" y="0.5" width="{w - 1:.0f}" height="{h - 1:.0f}" '
        f'fill="none" stroke="#888888" stroke-width="1"/>\n'
        f"</svg>\n"
    )


def _stamp_svg(label: str) -> str:
    return (
        '<svg xmlns="http://www.w3.org/2000/svg" width="240" height="86" viewBox="0 0 240 86">\n'
        '  <g transform="rotate(-6 120 43)">\n'
        '    <rect x="10" y="12" width="220" height="62" rx="6" fill="none" stroke="#B81D24" stroke-width="3.5"/>\n'
        '    <rect x="16" y="18" width="208" height="50" rx="3" fill="none" stroke="#B81D24" stroke-width="1.2"/>\n'
        '    <circle cx="42" cy="43" r="10" fill="none" stroke="#B81D24" stroke-width="2.0"/>\n'
        '    <path d="M 36 43 L 40 48 L 49 38" fill="none" stroke="#B81D24" stroke-width="2.2"/>\n'
        '    <line x1="64" y1="36" x2="204" y2="36" stroke="#B81D24" stroke-width="2.4"/>\n'
        '    <line x1="64" y1="50" x2="176" y2="50" stroke="#B81D24" stroke-width="1.8"/>\n'
        "  </g>\n"
        "</svg>\n"
    )


def _money_str(cents: int) -> str:
    return f"{cents / 100:.2f}"


def _build_c1(idx: int, rng: random.Random) -> DocSpec:
    doc_id = f"C1_{idx + 1:02d}"
    w_mm, h_mm = 210.0, 297.0
    inv_id = f"TAX-2026-{1001 + idx:04d}"
    date_iso = f"2026-{rng.randint(1, 12):02d}-{rng.randint(1, 28):02d}"
    sub_cents = rng.randint(15000, 98000)
    tax_cents = round(sub_cents * 0.19)
    tot_cents = sub_cents + tax_cents
    iban = make_iban("DE", f"37040044053201{3000 + idx:04d}")
    ean13 = make_ean13(f"400638133{100 + idx:03d}")

    fold_mode = ("Half-Fold (148.5 mm)", "C-Tri-Fold (99 / 198 mm)", "Z-Tri-Fold (99 / 198 mm)")[
        idx % 3
    ]
    clause_a = "Clause A: Verify every minor-unit line item strictly without character coercion across fold seams."
    clause_b = (
        "Clause B: Baseline straightness target <= 1.2 px at 300 DPI across C0 tri-fold creases."
    )
    lines = [
        f"Statutory Tax Statement - {inv_id}",
        f"Filing Date: {date_iso} | Fold Profile: {fold_mode}",
        f"Settlement IBAN: {iban}",
        "Line Item Amount (EUR)",
        f"101 Federal Assessment Base {_money_str(sub_cents)}",
        f"102 Statutory Surcharge (19.00%) {_money_str(tax_cents)}",
        "103 Deductions Applied 0.00",
        f"104 Total Payable Assessment {_money_str(tot_cents)}",
        clause_a,
        clause_b,
    ]

    typ = f"""#set page(width: {w_mm}mm, height: {h_mm}mm, margin: 16mm)
#set text(font: "New Computer Modern", size: 9pt)
#place(top + left, dx: 0mm, dy: 0mm)[#text(size: 13pt, weight: "bold")[Statutory Tax Statement - {inv_id}]]
#place(top + left, dx: 0mm, dy: 12mm)[Filing Date: {date_iso} | Fold Profile: {fold_mode}]
#place(top + left, dx: 0mm, dy: 20mm)[Settlement IBAN: #text(font: "DejaVu Sans Mono")[{iban}]]
#place(top + left, dx: 0mm, dy: 34mm)[
  #table(
    columns: (125mm, 48mm),
    stroke: 0.5pt + luma(60),
    inset: 4pt,
    [*Line Item*], [*Amount (EUR)*],
    [101 Federal Assessment Base], [{_money_str(sub_cents)}],
    [102 Statutory Surcharge (19.00%)], [{_money_str(tax_cents)}],
    [103 Deductions Applied], [0.00],
    [*104 Total Payable Assessment*], [*{_money_str(tot_cents)}*],
  )
]
#place(top + left, dx: 0mm, dy: 88mm)[
  #text(size: 8pt)[{clause_a}]
]
#place(top + left, dx: 0mm, dy: 98mm)[
  #text(size: 8pt)[{clause_b}]
]
#place(top + left, dx: -16mm, dy: 132.5mm)[#line(length: 210mm, stroke: (paint: luma(150), thickness: 0.6pt, dash: "dashed"))]
#place(top + left, dx: 0mm, dy: 142mm)[
  #image("barcode_ean13.svg", width: 52mm)
]
"""
    anchors = [
        {"line_id": "L1", "y_mm": 16.0 + 13.5, "x0_mm": 16.0, "x1_mm": 160.0},
        {"line_id": "L2", "y_mm": 16.0 + 21.5, "x0_mm": 16.0, "x1_mm": 165.0},
        {"line_id": "L3", "y_mm": 16.0 + 89.5, "x0_mm": 16.0, "x1_mm": 180.0},
        {"line_id": "L4", "y_mm": 16.0 + 99.5, "x0_mm": 16.0, "x1_mm": 180.0},
    ]
    return DocSpec(
        doc_id=doc_id,
        category="C1",
        title=f"Folded Tax Table {inv_id}",
        width_mm=w_mm,
        height_mm=h_mm,
        typ_source=typ,
        svgs={"barcode_ean13.svg": encode_barcode_svg("EAN_13", ean13)},
        utf8_transcript="\n".join(lines),
        critical_fields=[
            {"field": "invoice_id", "kind": "identifier", "value": inv_id},
            {"field": "date_iso", "kind": "iso_date", "value": date_iso},
            {"field": "iban", "kind": "iban", "value": iban},
            {
                "field": "total_amount",
                "kind": "money",
                "value": _money_str(tot_cents),
                "amount_minor_units": tot_cents,
                "currency": "EUR",
            },
        ],
        barcodes=[{"symbology": "EAN_13", "payload": ean13}],
        baseline_anchors=anchors,
        mtf50_targets=[],
    )


def _build_c2(idx: int, rng: random.Random) -> DocSpec:
    doc_id = f"C2_{idx + 1:02d}"
    w_mm, h_mm = 210.0, 297.0
    manifest_id = f"MAN-2026-{2001 + idx:04d}"
    date_iso = f"2026-{rng.randint(1, 12):02d}-{rng.randint(1, 28):02d}"
    val_cents = rng.randint(45000, 195000)
    code128 = f"MDOC-SHIP-{202600 + idx}"
    itf14 = make_itf14(f"10012345678{idx + 10:02d}")

    item_rows = []
    audit_line = "Crumple Relief Audit Line: 15-30 mm Z-displacement reconstruction must preserve dense 8.5pt table alignment."
    transcript_lines = [
        f"Freight & Customs Manifest - {manifest_id}",
        f"Dispatch Date: {date_iso} | Declared Value: {_money_str(val_cents)} USD",
        "SKU Description Qty Gross Weight",
    ]
    for r in range(12):
        sku = f"SKU-{idx + 1:02d}{r + 1:02d}"
        qty = rng.randint(2, 40)
        kg = f"{rng.uniform(1.2, 24.5):.2f}"
        item_rows.append(f"[{sku}], [Optical Assembly Lot {r + 1}], [{qty}], [{kg} kg],")
        transcript_lines.append(f"{sku} Optical Assembly Lot {r + 1} {qty} {kg} kg")
    transcript_lines.append(audit_line)

    typ = f"""#set page(width: {w_mm}mm, height: {h_mm}mm, margin: 15mm)
#set text(font: "New Computer Modern", size: 8.5pt)
#place(top + left, dx: 0mm, dy: 0mm)[#text(size: 13pt, weight: "bold")[Freight & Customs Manifest - {manifest_id}]]
#place(top + left, dx: 0mm, dy: 11mm)[Dispatch Date: {date_iso} | Declared Value: {_money_str(val_cents)} USD]
#place(top + left, dx: 0mm, dy: 21mm)[
  #table(
    columns: (32mm, 80mm, 25mm, 35mm),
    stroke: 0.4pt + luma(80),
    inset: 3.5pt,
    [*SKU*], [*Description*], [*Qty*], [*Gross Weight*],
    {chr(10).join("    " + r for r in item_rows)}
  )
]
#place(top + left, dx: 0mm, dy: 145mm)[
  #text(size: 8pt)[{audit_line}]
]
#place(top + left, dx: 0mm, dy: 162mm)[#image("barcode_c128.svg", width: 78mm)]
#place(top + left, dx: 92mm, dy: 162mm)[#image("barcode_itf14.svg", width: 78mm, height: {ITF_HEIGHT_MM}mm, fit: "stretch")]
"""
    anchors = [
        {"line_id": "L1", "y_mm": 15.0 + 12.2, "x0_mm": 15.0, "x1_mm": 165.0},
        {"line_id": "L2", "y_mm": 15.0 + 146.5, "x0_mm": 15.0, "x1_mm": 185.0},
    ]
    return DocSpec(
        doc_id=doc_id,
        category="C2",
        title=f"Dense Crumple Manifest {manifest_id}",
        width_mm=w_mm,
        height_mm=h_mm,
        typ_source=typ,
        svgs={
            "barcode_c128.svg": encode_barcode_svg("CODE_128", code128),
            "barcode_itf14.svg": encode_barcode_svg("ITF", itf14),
        },
        utf8_transcript="\n".join(transcript_lines),
        critical_fields=[
            {"field": "manifest_id", "kind": "identifier", "value": manifest_id},
            {"field": "date_iso", "kind": "iso_date", "value": date_iso},
            {
                "field": "declared_value",
                "kind": "money",
                "value": _money_str(val_cents),
                "amount_minor_units": val_cents,
                "currency": "USD",
            },
        ],
        barcodes=[
            {"symbology": "CODE_128", "payload": code128},
            {"symbology": "ITF", "payload": itf14},
        ],
        baseline_anchors=anchors,
        mtf50_targets=[],
    )


def _build_c3(idx: int, rng: random.Random) -> DocSpec:
    doc_id = f"C3_{idx + 1:02d}"
    w_mm, h_mm = 80.0, 220.0
    rcpt_id = f"POS-2026-{3001 + idx:04d}"
    date_iso = f"2026-{rng.randint(1, 12):02d}-{rng.randint(1, 28):02d}"
    p1 = rng.randint(450, 2500)
    p2 = rng.randint(600, 3200)
    p3 = rng.randint(300, 1800)
    sub = p1 + p2 + p3
    tax = round(sub * 0.08)
    tot = sub + tax
    ean13 = make_ean13(f"590123412{300 + idx:03d}")

    contrast_note = "FRESH THERMAL" if idx % 2 == 0 else "LOW-CONTRAST THERMAL"
    ink_luma = 0 if idx % 2 == 0 else 45

    typ = f"""#set page(width: {w_mm}mm, height: {h_mm}mm, margin: 5mm)
#set text(font: "DejaVu Sans Mono", size: 8pt, fill: luma({ink_luma}))
#place(top + left, dx: 0mm, dy: 0mm)[*CLEAN-ROOM MART \\#104*]
#place(top + left, dx: 0mm, dy: 6mm)[Receipt: {rcpt_id}]
#place(top + left, dx: 0mm, dy: 12mm)[Date: {date_iso} | {contrast_note}]
#place(top + left, dx: 0mm, dy: 19mm)[========================================]
#place(top + left, dx: 0mm, dy: 25mm)[01 Archival Paper 80g       {_money_str(p1):>8}]
#place(top + left, dx: 0mm, dy: 32mm)[02 Calibrated Ink Roll      {_money_str(p2):>8}]
#place(top + left, dx: 0mm, dy: 39mm)[03 Sleeve Pack Matte        {_money_str(p3):>8}]
#place(top + left, dx: 0mm, dy: 46mm)[========================================]
#place(top + left, dx: 0mm, dy: 52mm)[Subtotal (USD)              {_money_str(sub):>8}]
#place(top + left, dx: 0mm, dy: 59mm)[Sales Tax (8.00%)           {_money_str(tax):>8}]
#place(top + left, dx: 0mm, dy: 66mm)[*TOTAL DUE (USD)*           *{_money_str(tot):>8}*]
#place(top + left, dx: 0mm, dy: 78mm)[#image("barcode_ean13.svg", width: 64mm)]
"""
    transcript = "\n".join(
        [
            "CLEAN-ROOM MART #104",
            f"Receipt: {rcpt_id}",
            f"Date: {date_iso} | {contrast_note}",
            "========================================",
            f"01 Archival Paper 80g {_money_str(p1)}",
            f"02 Calibrated Ink Roll {_money_str(p2)}",
            f"03 Sleeve Pack Matte {_money_str(p3)}",
            "========================================",
            f"Subtotal (USD) {_money_str(sub)}",
            f"Sales Tax (8.00%) {_money_str(tax)}",
            f"TOTAL DUE (USD) {_money_str(tot)}",
        ]
    )
    anchors = [
        {"line_id": "L1", "y_mm": 5.0 + 7.2, "x0_mm": 5.0, "x1_mm": 72.0},
        {"line_id": "L2", "y_mm": 5.0 + 26.2, "x0_mm": 5.0, "x1_mm": 72.0},
        {"line_id": "L3", "y_mm": 5.0 + 53.2, "x0_mm": 5.0, "x1_mm": 72.0},
    ]
    return DocSpec(
        doc_id=doc_id,
        category="C3",
        title=f"80mm Thermal Receipt {rcpt_id}",
        width_mm=w_mm,
        height_mm=h_mm,
        typ_source=typ,
        svgs={"barcode_ean13.svg": encode_barcode_svg("EAN_13", ean13)},
        utf8_transcript=transcript,
        critical_fields=[
            {"field": "receipt_id", "kind": "identifier", "value": rcpt_id},
            {"field": "date_iso", "kind": "iso_date", "value": date_iso},
            {
                "field": "total_amount",
                "kind": "money",
                "value": _money_str(tot),
                "amount_minor_units": tot,
                "currency": "USD",
            },
        ],
        barcodes=[{"symbology": "EAN_13", "payload": ean13}],
        baseline_anchors=anchors,
        mtf50_targets=[],
    )


def _build_c4(idx: int, rng: random.Random) -> DocSpec:
    doc_id = f"C4_{idx + 1:02d}"
    w_mm, h_mm = 297.0, 210.0  # Landscape 2-page spread
    p_left = 100 + idx * 2
    p_right = p_left + 1
    edition_id = f"VOL-2026-{4001 + idx:04d}"
    date_iso = f"2026-{rng.randint(1, 12):02d}-{rng.randint(1, 28):02d}"

    para_left = (
        "Deterministic backward coordinate sampling evaluates every rectified pixel from "
        "raw sensor captures via Jacobian-anisotropic Lanczos-3 kernels. Meisters-Olech "
        "orientation constraints guarantee det J >= 0.15 across curved book gutters."
    )
    para_right = (
        "Lossless ITU-T T.88 Segment Type 39 encoding preserves thin serifs, decimal points, "
        "and diacritics without symbol-dictionary substitution. Margin thumb zones remain "
        "restricted outside the 4.0 mm ink moat."
    )
    typ = f"""#set page(width: {w_mm}mm, height: {h_mm}mm, margin: 12mm)
#set text(font: "Libertinus Serif", size: 9.5pt)
#place(top + left, dx: 0mm, dy: 0mm)[#text(size: 8pt, style: "italic")[Macrodoc Technical Monograph - {edition_id}]]
#place(top + left, dx: 145mm, dy: 0mm)[#text(size: 8pt, style: "italic")[Optical Dewarping & Gutter Reconstruction ({date_iso})]]
#place(top + left, dx: 136.5mm, dy: -12mm)[#line(length: 210mm, angle: 90deg, stroke: 0.6pt + luma(140))]
#place(top + left, dx: 0mm, dy: 14mm)[#box(width: 124mm)[#text(size: 11pt, weight: "bold")[Section {idx + 1}.1: Gutter Curvature & ARAP Univalence]\n\n{para_left}]]
#place(top + left, dx: 145mm, dy: 14mm)[#box(width: 124mm)[#text(size: 11pt, weight: "bold")[Section {idx + 1}.2: Lossless MRC & Margin Integrity]\n\n{para_right}]]
#place(top + left, dx: 0mm, dy: 175mm)[Page {p_left}]
#place(top + left, dx: 255mm, dy: 175mm)[Page {p_right}]
"""
    transcript = "\n".join(
        [
            f"Macrodoc Technical Monograph - {edition_id}",
            f"Optical Dewarping & Gutter Reconstruction ({date_iso})",
            f"Section {idx + 1}.1: Gutter Curvature & ARAP Univalence",
            f"Section {idx + 1}.2: Lossless MRC & Margin Integrity",
            para_left,
            para_right,
            f"Page {p_left}",
            f"Page {p_right}",
        ]
    )
    anchors = [
        {"line_id": "L1", "y_mm": 12.0 + 1.5, "x0_mm": 12.0, "x1_mm": 125.0},
        {"line_id": "L2", "y_mm": 12.0 + 15.5, "x0_mm": 12.0, "x1_mm": 130.0},
        {"line_id": "L3", "y_mm": 12.0 + 176.5, "x0_mm": 12.0, "x1_mm": 270.0},
    ]
    return DocSpec(
        doc_id=doc_id,
        category="C4",
        title=f"2-Page Book Spread {edition_id}",
        width_mm=w_mm,
        height_mm=h_mm,
        typ_source=typ,
        svgs={},
        utf8_transcript=transcript,
        critical_fields=[
            {"field": "edition_id", "kind": "identifier", "value": edition_id},
            {"field": "date_iso", "kind": "iso_date", "value": date_iso},
        ],
        barcodes=[],
        baseline_anchors=anchors,
        mtf50_targets=[],
    )


def _build_c5(idx: int, rng: random.Random) -> DocSpec:
    doc_id = f"C5_{idx + 1:02d}"
    w_mm, h_mm = 210.0, 297.0
    pass_num = f"X{50010000 + idx:08d}"
    dob = f"{rng.randint(72, 98):02d}{rng.randint(1, 12):02d}{rng.randint(1, 28):02d}"
    exp = f"31{rng.randint(1, 12):02d}{rng.randint(1, 28):02d}"
    surname = ("SPECIMEN", "ARCHIVAL", "VECTOR", "CALIBRATED", "OPTICAL")[idx % 5]
    given = f"TESTER{idx + 1:02d}"
    mrz1, mrz2 = make_icao_td3_mrz(
        pass_num, "UTO", dob, "F" if idx % 2 else "M", exp, surname, given
    )
    pdf417_payload = f"SPECIMEN|{pass_num}|{surname}|{given}|2031-12-31"
    issue_iso = f"2026-{rng.randint(1, 12):02d}-{rng.randint(1, 28):02d}"

    typ = f"""#set page(width: {w_mm}mm, height: {h_mm}mm, margin: 18mm)
#set text(font: "New Computer Modern", size: 9.5pt)
#place(top + left, dx: 0mm, dy: 0mm)[#text(size: 13pt, weight: "bold")[Specimen ICAO 9303 Credential & PDF417 Carrier]]
#place(top + left, dx: 0mm, dy: 14mm)[
  #rect(width: 170mm, height: 105mm, stroke: 0.8pt + black, fill: luma(248), inset: 8mm)[
    #text(size: 11pt, weight: "bold")[REPUBLIC OF UTOPIA - SPECIMEN TRAVEL CARD]
    #v(3mm)
    Document No: #text(font: "DejaVu Sans Mono")[{pass_num}] | Issued: {issue_iso} \\
    Holder: {surname}, {given}
    #v(4mm)
    #image("barcode_pdf417.svg", width: 88mm)
    #v(5mm)
    #text(font: "DejaVu Sans Mono", size: 8.5pt)[#raw("{mrz1}")] \\
    #text(font: "DejaVu Sans Mono", size: 8.5pt)[#raw("{mrz2}")]
  ]
]
"""
    transcript = "\n".join(
        [
            "Specimen ICAO 9303 Credential & PDF417 Carrier",
            "REPUBLIC OF UTOPIA - SPECIMEN TRAVEL CARD",
            f"Document No: {pass_num} | Issued: {issue_iso} Holder: {surname}, {given}",
            mrz1,
            mrz2,
        ]
    )
    anchors = [
        {"line_id": "L1", "y_mm": 18.0 + 2.5, "x0_mm": 18.0, "x1_mm": 165.0},
        {"line_id": "L2", "y_mm": 18.0 + 23.5, "x0_mm": 28.0, "x1_mm": 165.0},
    ]
    return DocSpec(
        doc_id=doc_id,
        category="C5",
        title=f"Specimen MRZ/PDF417 Card {pass_num}",
        width_mm=w_mm,
        height_mm=h_mm,
        typ_source=typ,
        svgs={"barcode_pdf417.svg": encode_barcode_svg("PDF_417", pdf417_payload)},
        utf8_transcript=transcript,
        critical_fields=[
            {"field": "document_number", "kind": "identifier", "value": pass_num},
            {"field": "issue_date", "kind": "iso_date", "value": issue_iso},
            {"field": "mrz_line1", "kind": "mrz", "value": mrz1},
            {"field": "mrz_line2", "kind": "mrz", "value": mrz2},
        ],
        barcodes=[{"symbology": "PDF_417", "payload": pdf417_payload}],
        baseline_anchors=anchors,
        mtf50_targets=[],
    )


def _build_c6(idx: int, rng: random.Random) -> DocSpec:
    doc_id = f"C6_{idx + 1:02d}"
    w_mm, h_mm = 210.0, 297.0
    ref_id = f"WOW-2026-{6001 + idx:04d}"
    date_iso = f"2026-{rng.randint(1, 12):02d}-{rng.randint(1, 28):02d}"
    amt_cents = rng.randint(25000, 145000)
    iban = make_iban("NL", f"91ABNA041716{4300 + idx:04d}")

    # Deliberately zero boxes, borders, or rules near page edges for white-on-white segmentation test.
    body_para = (
        "This clean-room white-on-white reference letter omits outer framing rules and corner crop marks so "
        "document boundary detection relies solely on physical sheet contrast over marble, melamine, birch, or linen counters."
    )
    typ = f"""#set page(width: {w_mm}mm, height: {h_mm}mm, margin: 22mm)
#set text(font: "Libertinus Serif", size: 10.5pt)
#place(top + left, dx: 0mm, dy: 0mm)[#text(size: 14pt, weight: "bold")[Border-Free Correspondence - {ref_id}]]
#place(top + left, dx: 0mm, dy: 16mm)[Effective Date: {date_iso}]
#place(top + left, dx: 0mm, dy: 26mm)[Remittance IBAN: #text(font: "DejaVu Sans Mono", size: 9.5pt)[{iban}]]
#place(top + left, dx: 0mm, dy: 38mm)[Authorized Settlement Sum: {_money_str(amt_cents)} EUR]
#place(top + left, dx: 0mm, dy: 54mm)[#box(width: 162mm)[{body_para}]]
"""
    transcript = "\n".join(
        [
            f"Border-Free Correspondence - {ref_id}",
            f"Effective Date: {date_iso}",
            f"Remittance IBAN: {iban}",
            f"Authorized Settlement Sum: {_money_str(amt_cents)} EUR",
            body_para,
        ]
    )
    anchors = [
        {"line_id": "L1", "y_mm": 22.0 + 1.5, "x0_mm": 22.0, "x1_mm": 165.0},
        {"line_id": "L2", "y_mm": 22.0 + 17.5, "x0_mm": 22.0, "x1_mm": 120.0},
        {"line_id": "L3", "y_mm": 22.0 + 27.5, "x0_mm": 22.0, "x1_mm": 150.0},
        {"line_id": "L4", "y_mm": 22.0 + 39.5, "x0_mm": 22.0, "x1_mm": 150.0},
    ]
    return DocSpec(
        doc_id=doc_id,
        category="C6",
        title=f"Border-Free White Sheet {ref_id}",
        width_mm=w_mm,
        height_mm=h_mm,
        typ_source=typ,
        svgs={},
        utf8_transcript=transcript,
        critical_fields=[
            {"field": "reference_id", "kind": "identifier", "value": ref_id},
            {"field": "date_iso", "kind": "iso_date", "value": date_iso},
            {"field": "iban", "kind": "iban", "value": iban},
            {
                "field": "settlement_sum",
                "kind": "money",
                "value": _money_str(amt_cents),
                "amount_minor_units": amt_cents,
                "currency": "EUR",
            },
        ],
        barcodes=[],
        baseline_anchors=anchors,
        mtf50_targets=[],
    )


def _build_c7(idx: int, _rng: random.Random) -> DocSpec:
    doc_id = f"C7_{idx + 1:02d}"
    w_mm, h_mm = 210.0, 297.0
    sheet_id = f"BC-2026-{7001 + idx:04d}"

    ean13 = make_ean13(f"401234567{700 + idx:03d}")
    code128 = f"MDOC-C7-{idx + 1:03d}-RXING"
    itf14 = make_itf14(f"20098765432{10 + idx:02d}")
    qr_payload = f"https://macrodoc.local/bench/{sheet_id}"
    dm_payload = f"DM-{sheet_id}"
    pdf417_payload = f"PDF417|{sheet_id}|CHECKED"

    typ = f"""#set page(width: {w_mm}mm, height: {h_mm}mm, margin: 14mm)
#set text(font: "DejaVu Sans Mono", size: 8.5pt)
#place(top + left, dx: 0mm, dy: 0mm)[#text(size: 12pt, weight: "bold")[Multi-Symbology Barcode Torture Sheet - {sheet_id}]]
#place(top + left, dx: 0mm, dy: 14mm)[EAN-13: {ean13}]
#place(top + left, dx: 0mm, dy: 20mm)[#image("bc_ean13.svg", width: 68mm)]
#place(top + left, dx: 96mm, dy: 14mm)[Code 128: {code128}]
#place(top + left, dx: 96mm, dy: 20mm)[#image("bc_code128.svg", width: 82mm)]
#place(top + left, dx: 0mm, dy: 64mm)[ITF-14: {itf14}]
#place(top + left, dx: 0mm, dy: 70mm)[#image("bc_itf14.svg", width: 82mm, height: {ITF_HEIGHT_MM}mm, fit: "stretch")]
#place(top + left, dx: 102mm, dy: 64mm)[QR Code: {qr_payload}]
#place(top + left, dx: 102mm, dy: 70mm)[#image("bc_qr.svg", width: 48mm)]
#place(top + left, dx: 0mm, dy: 144mm)[DataMatrix: {dm_payload}]
#place(top + left, dx: 0mm, dy: 150mm)[#image("bc_dm.svg", width: 42mm)]
#place(top + left, dx: 76mm, dy: 144mm)[PDF417: {pdf417_payload}]
#place(top + left, dx: 76mm, dy: 150mm)[#image("bc_pdf417.svg", width: 96mm)]
"""
    barcodes = [
        {"symbology": "EAN_13", "payload": ean13},
        {"symbology": "ITF", "payload": itf14},
        {"symbology": "DATA_MATRIX", "payload": dm_payload},
        {"symbology": "CODE_128", "payload": code128},
        {"symbology": "QR_CODE", "payload": qr_payload},
        {"symbology": "PDF_417", "payload": pdf417_payload},
    ]
    label_names = ("EAN-13", "ITF-14", "DataMatrix", "Code 128", "QR Code", "PDF417")
    transcript = "\n".join(
        [f"Multi-Symbology Barcode Torture Sheet - {sheet_id}"]
        + [f"{lbl}: {b['payload']}" for lbl, b in zip(label_names, barcodes, strict=True)]
    )
    anchors = [
        {"line_id": "L1", "y_mm": 14.0 + 2.5, "x0_mm": 14.0, "x1_mm": 170.0},
        {"line_id": "L2", "y_mm": 14.0 + 15.0, "x0_mm": 14.0, "x1_mm": 62.0},
    ]
    return DocSpec(
        doc_id=doc_id,
        category="C7",
        title=f"Multi-Symbology Barcode Sheet {sheet_id}",
        width_mm=w_mm,
        height_mm=h_mm,
        typ_source=typ,
        svgs={
            "bc_ean13.svg": encode_barcode_svg("EAN_13", ean13),
            "bc_code128.svg": encode_barcode_svg("CODE_128", code128),
            "bc_itf14.svg": encode_barcode_svg("ITF", itf14),
            "bc_qr.svg": encode_barcode_svg("QR_CODE", qr_payload),
            "bc_dm.svg": encode_barcode_svg("DATA_MATRIX", dm_payload),
            "bc_pdf417.svg": encode_barcode_svg("PDF_417", pdf417_payload),
        },
        utf8_transcript=transcript,
        critical_fields=[
            {"field": "sheet_id", "kind": "identifier", "value": sheet_id},
            {"field": "ean13", "kind": "identifier", "value": ean13},
            {"field": "itf14", "kind": "identifier", "value": itf14},
        ],
        barcodes=barcodes,
        baseline_anchors=anchors,
        mtf50_targets=[],
    )


def _build_c8(idx: int, rng: random.Random) -> DocSpec:
    doc_id = f"C8_{idx + 1:02d}"
    w_mm, h_mm = 210.0, 297.0
    chart_id = f"MTF-2026-{8001 + idx:04d}"
    date_iso = f"2026-{rng.randint(1, 12):02d}-{rng.randint(1, 28):02d}"

    # 5 ISO 12233 slanted-edge squares: center + 4 corners (exact normalized ROIs for MTF50 measurement)
    # Page margin = 15mm, content area dx in [0..180mm], dy in [0..267mm]
    # Target size = 34mm x 34mm
    targets_mm = [
        ("center", 73.0, 96.0, 34.0),
        ("top_left", 0.0, 22.0, 32.0),
        ("top_right", 148.0, 22.0, 32.0),
        ("bottom_left", 0.0, 210.0, 32.0),
        ("bottom_right", 148.0, 210.0, 32.0),
    ]
    margin = 15.0
    mtf_rois: list[dict] = []
    place_cmds: list[str] = []
    for name, dx, dy, sz in targets_mm:
        place_cmds.append(
            f'#place(top + left, dx: {dx}mm, dy: {dy}mm)[#image("edge_target.svg", width: {sz}mm)]'
        )
        # Inset ROI inside the slanted-edge square (avoiding outer 1px border)
        x0 = (margin + dx + sz * 0.12) / w_mm
        y0 = (margin + dy + sz * 0.12) / h_mm
        x1 = (margin + dx + sz * 0.88) / w_mm
        y1 = (margin + dy + sz * 0.88) / h_mm
        mtf_rois.append(
            {"region": name, "roi_norm": [round(x0, 4), round(y0, 4), round(x1, 4), round(y1, 4)]}
        )

    clause = (
        f"Forensic Clause {chart_id}: Under Profile B archival capture ({date_iso}), "
        "fluorescent highlighter over 7pt legal clauses, #2H graphite pencil annotations, and "
        "wet-ink stamps remain un-synthesized with linear-light envelope normalization."
    )

    clause_typ = clause.replace("#", "\\#")

    pencil_note = "#2H Pencil Margin Note: Inspect slanted-edge MTF50 >= 0.33 cy/px center, >= 0.27 cy/px corners."
    pencil_typ = pencil_note.replace("#", "\\#")

    typ = f"""#set page(width: {w_mm}mm, height: {h_mm}mm, margin: {margin}mm)
#set text(font: "New Computer Modern", size: 9pt)
#place(top + left, dx: 0mm, dy: 0mm)[#text(size: 12pt, weight: "bold")[ISO 12233 MTF50 & Forensic Annotation Sheet - {chart_id}]]
#place(top + left, dx: 0mm, dy: 9mm)[Calibration Date: {date_iso} | Target: Center & 4-Corner Slanted-Edge SFR]
{chr(10).join(place_cmds)}
#place(top + left, dx: 12mm, dy: 142mm)[#rect(width: 156mm, height: 14mm, fill: rgb(255, 242, 40, 110), stroke: none)]
#place(top + left, dx: 12mm, dy: 144mm)[#box(width: 156mm)[#text(size: 7.5pt)[{clause_typ}]]]
#place(top + left, dx: 12mm, dy: 164mm)[#text(fill: luma(110), style: "italic")[{pencil_typ}]]
#place(top + left, dx: 54mm, dy: 182mm)[#image("wet_stamp.svg", width: 62mm)]
#place(top + left, dx: 48mm, dy: 215mm)[
  #stack(dir: ltr, spacing: 3mm,
    rect(width: 12mm, height: 12mm, fill: rgb(195, 35, 35)),
    rect(width: 12mm, height: 12mm, fill: rgb(35, 145, 55)),
    rect(width: 12mm, height: 12mm, fill: rgb(30, 75, 195)),
    rect(width: 12mm, height: 12mm, fill: rgb(235, 200, 30)),
    rect(width: 12mm, height: 12mm, fill: luma(128)),
    rect(width: 12mm, height: 12mm, fill: luma(32)),
  )
]
"""
    anchors = [
        {"line_id": "L1", "y_mm": margin + 1.5, "x0_mm": margin, "x1_mm": margin + 170.0},
        {"line_id": "L2", "y_mm": margin + 10.5, "x0_mm": margin, "x1_mm": margin + 160.0},
    ]
    return DocSpec(
        doc_id=doc_id,
        category="C8",
        title=f"ISO 12233 MTF50 & Forensic Sheet {chart_id}",
        width_mm=w_mm,
        height_mm=h_mm,
        typ_source=typ,
        svgs={
            "edge_target.svg": _slanted_edge_svg(dark_left=True),
            "wet_stamp.svg": _stamp_svg(chart_id),
        },
        utf8_transcript="\n".join(
            [
                f"ISO 12233 MTF50 & Forensic Annotation Sheet - {chart_id}",
                f"Calibration Date: {date_iso} | Target: Center & 4-Corner Slanted-Edge SFR",
                clause,
                pencil_note,
            ]
        ),
        critical_fields=[
            {"field": "chart_id", "kind": "identifier", "value": chart_id},
            {"field": "date_iso", "kind": "iso_date", "value": date_iso},
        ],
        barcodes=[],
        baseline_anchors=anchors,
        mtf50_targets=mtf_rois,
    )


_BUILDERS = {
    "C1": _build_c1,
    "C2": _build_c2,
    "C3": _build_c3,
    "C4": _build_c4,
    "C5": _build_c5,
    "C6": _build_c6,
    "C7": _build_c7,
    "C8": _build_c8,
}


@dataclass(frozen=True)
class _PackRenderConfig:
    typst_bin: str
    pdftoppm_bin: str
    pdfs_dir: Path
    renders_dir: Path
    gt_dir: Path
    pdf_standard: str | None


def _compile_and_render_spec(
    spec: DocSpec,
    work: Path,
    cfg: _PackRenderConfig,
) -> tuple[Path, Path, Path]:
    work.mkdir(parents=True, exist_ok=True)
    for svg_name, svg_body in spec.svgs.items():
        (work / svg_name).write_text(svg_body, encoding="utf-8")
    typ_file = work / f"{spec.doc_id}.typ"
    typ_file.write_text(spec.typ_source, encoding="utf-8")

    pdf_path = cfg.pdfs_dir / f"{spec.doc_id}.pdf"
    cmd = [cfg.typst_bin, "compile", "--ignore-system-fonts"]
    if cfg.pdf_standard:
        cmd.extend(["--pdf-standard", cfg.pdf_standard])
    cmd.extend([str(typ_file), str(pdf_path)])
    comp = subprocess.run(cmd, capture_output=True, text=True, check=False)
    if comp.returncode != 0:
        raise RuntimeError(f"typst compile failed on {spec.doc_id}: {comp.stderr}")

    png_prefix = cfg.renders_dir / spec.doc_id
    ppm = subprocess.run(
        [cfg.pdftoppm_bin, "-png", "-r", "300", "-singlefile", str(pdf_path), str(png_prefix)],
        capture_output=True,
        text=True,
        check=False,
    )
    if ppm.returncode != 0 or ppm.stderr.strip():
        raise RuntimeError(f"pdftoppm failed on {spec.doc_id}: {ppm.stderr}")

    png_path = cfg.renders_dir / f"{spec.doc_id}.png"
    gt_payload = {
        "doc_id": spec.doc_id,
        "category": spec.category,
        "title": spec.title,
        "width_mm": spec.width_mm,
        "height_mm": spec.height_mm,
        "utf8_transcript": spec.utf8_transcript,
        "critical_fields": spec.critical_fields,
        "barcodes": spec.barcodes,
        "baseline_anchors": spec.baseline_anchors,
        "flatbed_600dpi_tiff": None,
        "mtf50_targets": spec.mtf50_targets,
    }
    gt_path = cfg.gt_dir / f"{spec.doc_id}.json"
    gt_path.write_text(json.dumps(gt_payload, indent=2), encoding="utf-8")
    return pdf_path, png_path, gt_path


def _verify_spec_barcodes(
    spec: DocSpec,
    png_path: Path,
    gt_path: Path,
    work: Path,
    bench_eval_bin: Path | None,
    verify_rxing: bool | None,
) -> tuple[str | None, int]:
    if verify_rxing is False or not spec.barcodes:
        return None, 0
    if bench_eval_bin is None:
        if verify_rxing is True:
            raise RuntimeError(
                "--verify-rxing requested but macrodoc-bench-eval binary was not found"
            )
        return "binary_missing_skipped", 0

    eval_out = work / "eval.json"
    ev = subprocess.run(
        [
            str(bench_eval_bin),
            "--image",
            str(png_path),
            "--ground-truth",
            str(gt_path),
            "--out",
            str(eval_out),
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    if ev.returncode != 0:
        if "placeholder contract" in ev.stderr and verify_rxing is None:
            return "placeholder_skipped", 0
        raise RuntimeError(
            f"macrodoc-bench-eval failed on {spec.doc_id} (rc={ev.returncode}): {ev.stderr}"
        )

    ev_data = json.loads(eval_out.read_text(encoding="utf-8"))
    bm = ev_data.get("barcode_match", {})
    matched = int(bm.get("matched_count", 0))
    expected = int(bm.get("expected_count", len(spec.barcodes)))
    if matched < expected:
        raise RuntimeError(
            f"Barcode self-validation mismatch on {spec.doc_id}: "
            f"matched {matched}/{expected}, missing={bm.get('missing_payloads')}"
        )
    return "verified", matched


def generate_torture_pack(
    out_dir: Path,
    docs_per_category: int = 3,
    seed: int = 20261213,
    verify_rxing: bool | None = None,
    pdf_standard: str | None = "a-2b",
) -> dict:
    """Generates clean-room C1-C8 Typst sheets, 300 DPI PNGs, and ground_truth JSONs."""
    if docs_per_category < 1:
        raise ValueError("--docs-per-category must be >= 1")

    typst_bin = shutil.which("typst")
    pdftoppm_bin = shutil.which("pdftoppm")
    if not typst_bin or not pdftoppm_bin:
        raise RuntimeError("typst and pdftoppm must be available in PATH (run inside nix develop)")

    verified_fonts = verify_nix_typst_fonts(typst_bin)
    bench_eval_bin = find_bench_eval_bin(_canonical_repo_root())

    pdfs_dir = out_dir / "pdfs"
    renders_dir = out_dir / "renders_300dpi"
    gt_dir = out_dir / "ground_truth"
    pdfs_dir.mkdir(parents=True, exist_ok=True)
    renders_dir.mkdir(parents=True, exist_ok=True)
    gt_dir.mkdir(parents=True, exist_ok=True)

    render_cfg = _PackRenderConfig(
        typst_bin=typst_bin,
        pdftoppm_bin=pdftoppm_bin,
        pdfs_dir=pdfs_dir,
        renders_dir=renders_dir,
        gt_dir=gt_dir,
        pdf_standard=pdf_standard,
    )
    rng = random.Random(seed)  # noqa: S311  # deterministic non-crypto torture pack RNG
    manifest_docs: list[dict] = []
    total_barcodes = 0
    verified_barcodes = 0
    rxing_status = "skipped"

    with tempfile.TemporaryDirectory() as tmpdir:
        tmp_path = Path(tmpdir)
        for cat in CATEGORIES:
            builder = _BUILDERS[cat]
            for idx in range(docs_per_category):
                spec = builder(idx, rng)
                work = tmp_path / spec.doc_id
                pdf_path, png_path, gt_path = _compile_and_render_spec(spec, work, render_cfg)
                total_barcodes += len(spec.barcodes)

                new_status, matched = _verify_spec_barcodes(
                    spec, png_path, gt_path, work, bench_eval_bin, verify_rxing
                )
                if new_status is not None:
                    rxing_status = new_status
                verified_barcodes += matched

                manifest_docs.append(
                    {
                        "doc_id": spec.doc_id,
                        "category": spec.category,
                        "pdf_path": str(pdf_path.relative_to(out_dir)),
                        "png_300dpi_path": str(png_path.relative_to(out_dir)),
                        "ground_truth_path": str(gt_path.relative_to(out_dir)),
                        "barcode_count": len(spec.barcodes),
                    }
                )

    summary = {
        "corpus_name": "Macrodoc Printable Clean-Room Torture Pack",
        "docs_per_category": docs_per_category,
        "total_docs": len(manifest_docs),
        "categories": list(CATEGORIES),
        "nix_verified_fonts": verified_fonts,
        "total_barcodes": total_barcodes,
        "verified_barcodes": verified_barcodes,
        "rxing_validation_status": rxing_status,
        "documents": manifest_docs,
    }
    (out_dir / "manifest.json").write_text(json.dumps(summary, indent=2), encoding="utf-8")
    return summary


def main() -> int:
    parser = argparse.ArgumentParser(description="Generate clean-room C1-C8 printable torture pack")
    parser.add_argument(
        "--docs-per-category", type=int, default=3, help="3 (24 docs) or 15 (120 docs)"
    )
    parser.add_argument(
        "--out-dir",
        type=Path,
        default=Path(".direnv/benchmarks/torture-pack"),
        help="Output directory",
    )
    parser.add_argument("--seed", type=int, default=20261213)
    group = parser.add_mutually_exclusive_group()
    group.add_argument(
        "--verify-rxing",
        dest="verify_rxing",
        action="store_true",
        default=None,
        help="Require macrodoc-bench-eval barcode verification",
    )
    group.add_argument(
        "--skip-rxing",
        dest="verify_rxing",
        action="store_false",
        help="Skip macrodoc-bench-eval barcode verification",
    )
    args = parser.parse_args()

    summary = generate_torture_pack(
        out_dir=args.out_dir,
        docs_per_category=args.docs_per_category,
        seed=args.seed,
        verify_rxing=args.verify_rxing,
    )
    print(
        f"Generated {summary['total_docs']} printable C1-C8 sheets "
        f"({summary['docs_per_category']}/category, {summary['total_barcodes']} barcodes, "
        f"rxing={summary['rxing_validation_status']}) in {args.out_dir}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
