#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Generate high-variety clean-room 8-template synthetic documents and printable real-photo
holdout master sheets using Typst (Apache-2.0).

Strictly uses Typst/OSI/OFL bundled fonts (Libertinus Serif, New Computer Modern,
DejaVu Sans Mono, Noto Sans CJK SC/JP/KR) and CC0-1.0 procedural content. Zero Project Gutenberg,
Doc3D, WarpDoc, DIR300, fh2019ustc, or Surya provenance.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import random
import shutil
import subprocess
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from pathlib import Path

from PIL import Image

from macrodoc_dev.cleanroom.core.ml_pipeline_common import (
    BANNED_PROVENANCE_TOKENS,
    atomic_write_json,
    atomic_write_text,
    cleanup_stale_tmps,
    derive_seed,
    repo_root,
)
from macrodoc_dev.cleanroom.core.typst_doc_templates import (
    ACCOUNT_NAMES,
    ALL_LATIN_FONTS,
    BUILDERS,
    CHAPTER_TITLES,
    CURRENCIES,
    ITEM_NOUNS,
    TEMPLATE_NAMES,
    VENDORS,
    bars_typst,
    qr_matrix_typst,
    unique_paragraph,
)

ALLOWED_SPDX = {"Apache-2.0", "MIT", "SIL OFL-1.1", "CC0-1.0", "MPL-2.0"}
BUNDLED_FONTS = (
    "Libertinus Serif",
    "New Computer Modern",
    "DejaVu Sans Mono",
    "Noto Sans CJK SC",
    "Noto Sans CJK JP",
    "Noto Sans CJK KR",
)
TARGET_W = 1024
TARGET_H = 1448
CORPUS_SCHEMA_VERSION = 4

HOLDOUT_SHEET_CATEGORIES = (
    "invoice",
    "receipt",
    "dense_prose_book",
    "table_ledger",
    "barcode_qr",
    "light_ink_form",
)


def _holdout_a4_wrapper(
    sheet_id: str,
    category: str,
    body: str,
    *,
    font: str = "Libertinus Serif",
    size_pt: float = 10.0,
    ink_hex: str = "#111111",
    fill_hex: str = "#ffffff",
) -> str:
    """Wrap a printable A4 holdout sheet with clean outer registration corner marks & footer ID."""
    return f"""#set page(
  width: 210mm,
  height: 297mm,
  margin: (top: 16mm, bottom: 18mm, left: 16mm, right: 16mm),
  fill: rgb("{fill_hex}"),
  background: [
    #place(top + left, dx: 6mm, dy: 6mm)[#line(length: 6mm, stroke: 0.6pt + rgb("#444444"))]#place(top + left, dx: 6mm, dy: 6mm)[#line(angle: 90deg, length: 6mm, stroke: 0.6pt + rgb("#444444"))]
    #place(top + right, dx: -6mm, dy: 6mm)[#line(length: 6mm, stroke: 0.6pt + rgb("#444444"))]#place(top + right, dx: -6mm, dy: 6mm)[#line(angle: 90deg, length: 6mm, stroke: 0.6pt + rgb("#444444"))]
    #place(bottom + left, dx: 6mm, dy: -6mm)[#line(length: 6mm, stroke: 0.6pt + rgb("#444444"))]#place(bottom + left, dx: 6mm, dy: -12mm)[#line(angle: 90deg, length: 6mm, stroke: 0.6pt + rgb("#444444"))]
    #place(bottom + right, dx: -6mm, dy: -6mm)[#line(length: 6mm, stroke: 0.6pt + rgb("#444444"))]#place(bottom + right, dx: -6mm, dy: -12mm)[#line(angle: 90deg, length: 6mm, stroke: 0.6pt + rgb("#444444"))]
  ],
  footer: [
    #set text(font: "DejaVu Sans Mono", size: 7.2pt, fill: rgb("#555555"))
    #line(length: 100%, stroke: 0.35pt + rgb("#cccccc"))
    #v(2pt)
    `{sheet_id}` · category=`{category}` · A4 210x297mm · MacroDoc Real-Photo Holdout (CC0-1.0)
  ],
)
#set text(font: "{font}", size: {size_pt:.1f}pt, fill: rgb("{ink_hex}"))
{body}
"""


def build_real_holdout_sheet(sheet_idx: int, seed: int) -> tuple[str, dict]:
    """Build one printable A4 CC0-1.0 real-photo holdout sheet across 6 diverse categories."""
    rng = random.Random(derive_seed(seed, sheet_idx, "real_holdout_sheet"))  # noqa: S311  # deterministic non-crypto sheet RNG
    category = HOLDOUT_SHEET_CATEGORIES[sheet_idx % len(HOLDOUT_SHEET_CATEGORIES)]
    sheet_id = f"HOLDOUT-SHEET-{sheet_idx + 1:03d}"
    vendor, addr = VENDORS[sheet_idx % len(VENDORS)]
    currency = CURRENCIES[sheet_idx % len(CURRENCIES)]
    date_iso = f"2026-{(sheet_idx % 12) + 1:02d}-{(sheet_idx % 27) + 1:02d}"

    if category == "invoice":
        items_rows = []
        sub = 0
        for k in range(8):
            qty = rng.randint(1, 5)
            unit = rng.randint(450, 9800)
            line_c = qty * unit
            sub += line_c
            items_rows.append(
                f"  [{ITEM_NOUNS[(sheet_idx * 3 + k) % len(ITEM_NOUNS)]}], [{qty}], [{unit / 100:,.2f}], [{line_c / 100:,.2f}],"
            )
        vat = round(sub * 0.19)
        tot = sub + vat
        body = f"""
#grid(
  columns: (1fr, auto),
  [*{vendor}* \\ {addr}],
  [#align(right)[*COMMERCIAL INVOICE* \\ `{sheet_id}` \\ Date: {date_iso}]],
)
#v(8pt)
#line(length: 100%, stroke: 0.9pt)
#v(6pt)
#table(
  columns: (2.4fr, 0.5fr, 0.9fr, 1fr),
  stroke: 0.45pt + rgb("#888888"),
  inset: 5pt,
  [*Description*], [*Qty*], [*Unit ({currency})*], [*Amount ({currency})*],
{chr(10).join(items_rows)}
  [*Subtotal*], [], [], [{sub / 100:,.2f}],
  [VAT (19.0%)], [], [], [{vat / 100:,.2f}],
  [*Total Due*], [], [], [*{tot / 100:,.2f}*],
)
#v(10pt)
IBAN: `DE89370400440532013000` · Payment Terms: Net 30 Days · Ref: `MD-H-{sheet_idx + 1:04d}`
#v(8pt)
{unique_paragraph(rng, sheet_idx, 1, sentences=3)}
"""
        src = _holdout_a4_wrapper(sheet_id, category, body, font="Libertinus Serif", size_pt=9.8)
    elif category == "receipt":
        items_rows = []
        sub = 0
        for k in range(10):
            qty = rng.randint(1, 4)
            amt = rng.randint(180, 4200)
            sub += amt
            items_rows.append(
                f"  [{ITEM_NOUNS[(sheet_idx * 5 + k) % len(ITEM_NOUNS)][:24]}], [{qty}], [{amt / 100:.2f}],"
            )
        tax = round(sub * 0.0825)
        tot = sub + tax
        body = f"""
#align(center)[
  #box(width: 82mm, stroke: (dash: "dashed", paint: rgb("#888888"), thickness: 0.5pt), inset: 8pt)[
    #align(center)[
      *{vendor}* \\
      {addr} \\
      POS `{sheet_id}` · {date_iso} 14:22
    ]
    #line(length: 100%, stroke: 0.6pt)
    #table(
      columns: (2.2fr, 0.4fr, 0.9fr),
      stroke: none,
      inset: 2.5pt,
      [*ITEM*], [*Q*], [*AMT*],
{chr(10).join(items_rows)}
    )
    #line(length: 100%, stroke: (dash: "dashed", thickness: 0.6pt))
    #grid(
      columns: (1fr, auto),
      row-gutter: 3pt,
      [SUBTOTAL], [{currency} {sub / 100:.2f}],
      [TAX 8.25%], [{currency} {tax / 100:.2f}],
      [*TOTAL*], [*{currency} {tot / 100:.2f}*],
    )
    #v(6pt)
    #align(center)[{bars_typst(sheet_idx * 29 + 7, 45, 24.0)}]
  ]
]
#v(10pt)
#align(center)[#text(size: 8.0pt, fill: rgb("#555555"))[Cut along dashed line for narrow 80mm receipt captures, or shoot full sheet.]]
"""
        src = _holdout_a4_wrapper(sheet_id, category, body, font="DejaVu Sans Mono", size_pt=8.4)
    elif category == "dense_prose_book":
        paras_l = [
            f"*§{sheet_idx + 1}.{i + 1}* {unique_paragraph(rng, sheet_idx, i + 1, sentences=3)}"
            for i in range(6)
        ]
        paras_r = [
            f"*§{sheet_idx + 1}.{i + 7}* {unique_paragraph(rng, sheet_idx, i + 7, sentences=3)}"
            for i in range(6)
        ]
        body = f"""
= {CHAPTER_TITLES[sheet_idx % len(CHAPTER_TITLES)]} — Monograph Excerpt #{sheet_idx + 1}
#v(4pt)
#line(length: 100%, stroke: 0.5pt)
#v(6pt)
#columns(2, gutter: 14pt)[
{chr(10).join(p + chr(10) for p in paras_l + paras_r)}
]
"""
        src = _holdout_a4_wrapper(sheet_id, category, body, font="New Computer Modern", size_pt=8.8)
    elif category == "table_ledger":
        borderless = (sheet_idx // len(HOLDOUT_SHEET_CATEGORIES)) % 2 == 1
        stroke = "none" if borderless else '0.4pt + rgb("#94a3b8")'
        rows = []
        t1, t2 = 0, 0
        for k, acct in enumerate(ACCOUNT_NAMES[:14]):
            q1 = rng.randint(15000, 290000)
            q2 = rng.randint(15000, 290000)
            t1 += q1
            t2 += q2
            rows.append(
                f"  [{4000 + k * 10}], [{acct}], [{q1 / 100:,.2f}], [{q2 / 100:,.2f}], [{((q2 - q1) / max(q1, 1)) * 100.0:+.1f}%],"
            )
        body = f"""
*ARCHIVAL TABULAR LEDGER · `{sheet_id}`* #h(1fr) *Style: {"Borderless" if borderless else "Grid"}*
#line(length: 100%, stroke: 0.9pt)
#v(6pt)
#table(
  columns: (0.6fr, 2.2fr, 1fr, 1fr, 0.7fr),
  stroke: {stroke},
  inset: 4.5pt,
  [*Code*], [*Operating Line*], [*Q1 ({currency})*], [*Q2 ({currency})*], [*Delta*],
{chr(10).join(rows)}
  [], [*Consolidated Total*], [*{t1 / 100:,.2f}*], [*{t2 / 100:,.2f}*], [*{((t2 - t1) / max(t1, 1)) * 100.0:+.1f}%*],
)
#v(8pt)
{unique_paragraph(rng, sheet_idx, 20, sentences=2)}
"""
        src = _holdout_a4_wrapper(sheet_id, category, body, font="Libertinus Serif", size_pt=9.2)
    elif category == "barcode_qr":
        ean_digits = "".join(str(rng.randint(0, 9)) for _ in range(12))
        chk = (
            10 - (sum(int(d) * (1 if i % 2 == 0 else 3) for i, d in enumerate(ean_digits)) % 10)
        ) % 10
        ean13 = ean_digits + str(chk)
        code128 = f"MD-HOLD-{sheet_idx + 1:03d}-{rng.randint(1000, 9999)}"
        body = f"""
*MULTI-SYMBOLOGY BARCODE & HIGH-FREQUENCY RESOLUTION TARGET · `{sheet_id}`*
#v(10pt)
#grid(
  columns: (1fr, 1fr),
  row-gutter: 18pt,
  column-gutter: 16pt,
  [*EAN-13:* `{ean13}` \\ {bars_typst(sheet_idx * 41 + 1, 59, 52.0)}],
  [*Code 128:* `{code128}` \\ {bars_typst(sheet_idx * 41 + 2, 67, 52.0)}],
  [*QR Matrix (21x21):* `{code128}` \\ {qr_matrix_typst(sheet_idx * 41 + 3, 21, 4.0)}],
  [*Stacked Linear & Microtext:* \\ {bars_typst(sheet_idx * 41 + 4, 53, 22.0)} #v(6pt) {bars_typst(sheet_idx * 41 + 5, 53, 22.0)} #v(6pt) #text(size: 6.5pt)[Microtext check 6.5pt: 0123456789 ABCDEFGHIJKLMNOPQRSTUVWXYZ]],
)
#v(12pt)
{unique_paragraph(rng, sheet_idx, 30, sentences=3)}
"""
        src = _holdout_a4_wrapper(sheet_id, category, body, font="DejaVu Sans Mono", size_pt=8.8)
    else:  # light_ink_form
        light_ink = rng.choice(("#6e737b", "#7c818a", "#868b94"))
        rule_hex = "#c5cad2"
        body = f"""
#box(stroke: 0.6pt + rgb("{rule_hex}"), inset: 8pt, width: 100%)[
  *LOW-CONTRAST ARCHIVAL FORM · `{sheet_id}`* #h(1fr) *DATE: {date_iso}*
]
#v(8pt)
#grid(
  columns: (1fr, 1fr),
  gutter: 10pt,
  [#box(stroke: 0.45pt + rgb("{rule_hex}"), inset: 6pt, width: 100%)[Applicant / Entity: \\ #v(10pt) {vendor}]],
  [#box(stroke: 0.45pt + rgb("{rule_hex}"), inset: 6pt, width: 100%)[Reference ID: \\ #v(10pt) `LC-{sheet_idx + 1:04d}-2026`]],
)
#v(10pt)
#table(
  columns: (0.6fr, 2.2fr, 1fr, 1fr),
  stroke: 0.4pt + rgb("{rule_hex}"),
  inset: 5pt,
  [*Item*], [*Low-Contrast Declaration Field*], [*Nominal*], [*Check*],
  [01], [White-on-white margin edge preservation test], [14.20 mm], [[X] Pass],
  [02], [Thin-stroke hairline rule and punctuation rescue], [0.40 pt], [[X] Pass],
  [03], [Light-ink decimal currency reconciliation], [{currency} 1,248.75], [[ ] Review],
  [04], [Fold crease continuity across muted shading], [35.0 deg], [[ ] Review],
)
#v(10pt)
{unique_paragraph(rng, sheet_idx, 40, sentences=3)}
#v(8pt)
{unique_paragraph(rng, sheet_idx, 41, sentences=3)}
#v(14pt)
Signature: #line(length: 55%, stroke: 0.45pt + rgb("{rule_hex}")) #h(1fr) Initials: `[   ]`
"""
        src = _holdout_a4_wrapper(
            sheet_id, category, body, font="New Computer Modern", size_pt=9.4, ink_hex=light_ink
        )

    meta = {
        "sheet_id": sheet_id,
        "sheet_idx": sheet_idx,
        "category": category,
        "paper_size_mm": [210, 297],
        "recommended_split": "dev" if (sheet_idx % 2) == 0 else "test",
        "license_spdx": "CC0-1.0",
        "generator_spdx": "Apache-2.0",
    }
    return src, meta


def verify_provenance(manifest: list[dict]) -> None:
    serialized = json.dumps(manifest).lower()
    for banned in BANNED_PROVENANCE_TOKENS:
        if banned in serialized:
            raise ValueError(f"Forbidden dataset/license token detected: {banned}")
    for entry in manifest:
        if entry.get("license_spdx") not in ALLOWED_SPDX:
            raise ValueError(f"Non-approved SPDX in manifest: {entry}")


def resolve_font_paths(cli_font_path: str | None) -> list[str]:
    raw = cli_font_path if cli_font_path is not None else os.environ.get("TYPST_FONT_PATHS", "")
    paths: list[str] = []
    for entry in raw.split(os.pathsep):
        cleaned = entry.strip()
        if cleaned and Path(cleaned).exists():
            paths.append(cleaned)
    return paths


def verify_typst_fonts(typst_bin: str, font_paths: list[str], *, require_cjk: bool = True) -> None:
    cmd = [typst_bin, "fonts", "--ignore-system-fonts"]
    for fp in font_paths:
        cmd.extend(["--font-path", fp])
    proc = subprocess.run(cmd, check=True, capture_output=True, text=True)
    available = {line.strip() for line in proc.stdout.splitlines() if line.strip()}
    required = BUNDLED_FONTS if require_cjk else ALL_LATIN_FONTS
    missing = [font for font in required if font not in available]
    if missing:
        raise RuntimeError(
            f"Typst --ignore-system-fonts missing required fonts {missing}. "
            f"Resolved font_paths={font_paths}; available sample={sorted(available)[:12]}"
        )


@dataclass(frozen=True)
class CorpusCompileConfig:
    out_dir: Path
    typst_bin: str | None
    do_compile: bool
    seed: int
    font_paths: list[str]
    resume: bool = True


def compile_one(
    idx: int,
    cfg: CorpusCompileConfig,
    *,
    cached_item: dict | None = None,
) -> dict:
    rng = random.Random(derive_seed(cfg.seed, idx, "typst_doc"))  # noqa: S311  # deterministic non-crypto corpus RNG
    builder = BUILDERS[idx % len(BUILDERS)]
    src, meta = builder(idx, rng)
    typ_sha = hashlib.sha256(src.encode("utf-8")).hexdigest()

    typ_rel = f"typ/doc_{idx:05d}.typ"
    typ_path = cfg.out_dir / typ_rel
    typ_path.parent.mkdir(parents=True, exist_ok=True)
    if not (cfg.resume and typ_path.is_file() and typ_path.read_text(encoding="utf-8") == src):
        atomic_write_text(typ_path, src)

    gt = {
        "doc_idx": idx,
        "typ_relpath": typ_rel,
        "typ_sha256": typ_sha,
        "fonts": list(BUNDLED_FONTS),
        "license_spdx": "CC0-1.0",
        "generator_spdx": "Apache-2.0",
        **meta,
    }

    if cfg.do_compile:
        if not cfg.typst_bin:
            raise RuntimeError("typst binary not found in PATH")
        png_rel = f"png/doc_{idx:05d}.png"
        png_path = cfg.out_dir / png_rel
        png_path.parent.mkdir(parents=True, exist_ok=True)

        reused = False
        if (
            cfg.resume
            and png_path.is_file()
            and png_path.stat().st_size > 0
            and cached_item is not None
            and cached_item.get("typ_sha256") == typ_sha
            and cached_item.get("png_relpath") == png_rel
            and cached_item.get("png_sha256")
        ):
            gt["png_relpath"] = png_rel
            gt["width"] = TARGET_W
            gt["height"] = TARGET_H
            gt["png_sha256"] = cached_item["png_sha256"]
            reused = True

        if not reused:
            font_flags: list[str] = []
            for fp in cfg.font_paths:
                font_flags.extend(["--font-path", fp])
            tmp_png = png_path.with_name(f".{png_path.stem}.tmp.{os.getpid()}.png")
            try:
                subprocess.run(
                    [
                        cfg.typst_bin,
                        "compile",
                        "--ignore-system-fonts",
                        *font_flags,
                        "--format",
                        "png",
                        "--ppi",
                        "144",
                        "--pages",
                        "1",
                        str(typ_path),
                        str(tmp_png),
                    ],
                    check=True,
                )
                with Image.open(tmp_png) as im:
                    if im.size != (TARGET_W, TARGET_H):
                        resized = im.convert("RGB").resize(
                            (TARGET_W, TARGET_H), Image.Resampling.LANCZOS
                        )
                        resized.save(tmp_png)
                os.replace(tmp_png, png_path)
            finally:
                tmp_png.unlink(missing_ok=True)
            gt["png_relpath"] = png_rel
            gt["width"] = TARGET_W
            gt["height"] = TARGET_H
            gt["png_sha256"] = hashlib.sha256(png_path.read_bytes()).hexdigest()

    return gt


def generate_real_holdout_sheets(
    out_dir: Path,
    *,
    count: int,
    seed: int,
    typst_bin: str | None,
    do_compile: bool,
    font_paths: list[str],
    ppi: int = 300,
) -> dict:
    """Emit printable CC0-1.0 A4 holdout master sheets + flatbed GT metadata & manifest template."""
    out_dir.mkdir(parents=True, exist_ok=True)
    cleanup_stale_tmps(out_dir)

    if do_compile:
        if not typst_bin:
            raise RuntimeError("typst binary not found in PATH")
        verify_typst_fonts(typst_bin, font_paths, require_cjk=False)

    font_flags: list[str] = []
    for fp in font_paths:
        font_flags.extend(["--font-path", fp])

    sheets: list[dict] = []
    for idx in range(count):
        src, meta = build_real_holdout_sheet(idx, seed)
        typ_rel = f"typ/sheet_{idx + 1:03d}_{meta['category']}.typ"
        typ_path = out_dir / typ_rel
        typ_path.parent.mkdir(parents=True, exist_ok=True)
        atomic_write_text(typ_path, src)
        entry = {
            **meta,
            "typ_relpath": typ_rel,
            "typ_sha256": hashlib.sha256(src.encode("utf-8")).hexdigest(),
        }
        if do_compile and typst_bin:
            pdf_rel = f"pdf/sheet_{idx + 1:03d}_{meta['category']}.pdf"
            png_rel = f"flatbed_ref/sheet_{idx + 1:03d}_{meta['category']}.png"
            pdf_path = out_dir / pdf_rel
            png_path = out_dir / png_rel
            pdf_path.parent.mkdir(parents=True, exist_ok=True)
            png_path.parent.mkdir(parents=True, exist_ok=True)
            subprocess.run(
                [
                    typst_bin,
                    "compile",
                    "--ignore-system-fonts",
                    *font_flags,
                    "--format",
                    "pdf",
                    str(typ_path),
                    str(pdf_path),
                ],
                check=True,
            )
            subprocess.run(
                [
                    typst_bin,
                    "compile",
                    "--ignore-system-fonts",
                    *font_flags,
                    "--format",
                    "png",
                    "--ppi",
                    str(ppi),
                    "--pages",
                    "1",
                    str(typ_path),
                    str(png_path),
                ],
                check=True,
            )
            entry["pdf_relpath"] = pdf_rel
            entry["pdf_sha256"] = hashlib.sha256(pdf_path.read_bytes()).hexdigest()
            entry["flatbed_ref_png_relpath"] = png_rel
            entry["flatbed_ref_png_sha256"] = hashlib.sha256(png_path.read_bytes()).hexdigest()
        sheets.append(entry)

    verify_provenance(sheets)

    # Stratified 100-dev / 100-test capture plan with strictly disjoint sheet_ids across splits
    dev_sheets = [s["sheet_id"] for s in sheets if s["recommended_split"] == "dev"] or [
        sheets[0]["sheet_id"]
    ]
    test_sheets = [s["sheet_id"] for s in sheets if s["recommended_split"] == "test"] or [
        sheets[-1]["sheet_id"]
    ]
    capture_plan = {
        "target_counts": {"dev": 100, "test": 100},
        "disjoint_sheet_ids": {"dev": dev_sheets, "test": test_sheets},
        "strata_targets_per_split": {
            "white_on_white_min_fraction": 0.40,
            "surfaces": ["white_desk_or_sheet", "warm_wood", "dark_matte", "patterned_cloth"],
            "deformations": [
                "flat_tilted_35deg",
                "single_fold",
                "multi_fold_crumple",
                "curl",
                "book_gutter",
            ],
            "framing": ["centered", "off_center", "partial_edge", "margin_thumb"],
            "lighting": ["daylight", "warm_lamp", "harsh_shadow", "oblique_glare"],
        },
    }
    sheets_manifest = {
        "schema_version": 1,
        "kit": "MacroDoc-RealPhoto-Holdout-CC0",
        "seed": int(seed),
        "sheet_count": len(sheets),
        "categories": list(HOLDOUT_SHEET_CATEGORIES),
        "capture_plan": capture_plan,
        "sheets": sheets,
    }
    atomic_write_json(out_dir / "real_holdout_sheets_manifest.json", sheets_manifest)

    # Emit a concrete manifest template showing the exact schema enforced by eval_real_holdout.py
    template_manifest = {
        "schema_version": 1,
        "kit": "MacroDoc-RealPhoto-Holdout-CC0",
        "description": "Populate with 100 dev and 100 untouched test real-camera captures (disjoint sheet_ids and sessions).",
        "samples": [
            {
                "sample_id": "dev_001",
                "split": "dev",
                "sheet_id": dev_sheets[0],
                "capture_session_id": "session_dev_01",
                "category": "invoice",
                "photo_path": "photos/dev/dev_001.jpg",
                "flatbed_gt_path": sheets[0].get(
                    "flatbed_ref_png_relpath", "flatbed_ref/sheet_001_invoice.png"
                ),
                "surface": "white_desk_or_sheet",
                "is_white_negative": True,
                "deformation": "flat_tilted_35deg",
                "tilt_deg": 32.0,
                "framing": "off_center",
                "has_margin_thumb": False,
                "quad_corners_px": [
                    [180.0, 140.0],
                    [2820.0, 210.0],
                    [120.0, 3810.0],
                    [2910.0, 3720.0],
                ],
                "mask_path": None,
                "finger_mask_path": None,
                "gt_g0_uv_path": None,
                "gt_c_crease_path": None,
            },
            {
                "sample_id": "test_001",
                "split": "test",
                "sheet_id": test_sheets[0],
                "capture_session_id": "session_test_01",
                "category": "receipt",
                "photo_path": "photos/test/test_001.jpg",
                "flatbed_gt_path": sheets[1].get(
                    "flatbed_ref_png_relpath", "flatbed_ref/sheet_002_receipt.png"
                )
                if len(sheets) > 1
                else None,
                "surface": "warm_wood",
                "is_white_negative": False,
                "deformation": "curl",
                "tilt_deg": 24.0,
                "framing": "centered",
                "has_margin_thumb": True,
                "quad_corners_px": [
                    [640.0, 200.0],
                    [2360.0, 240.0],
                    [580.0, 3790.0],
                    [2420.0, 3740.0],
                ],
                "mask_path": None,
                "finger_mask_path": None,
                "gt_g0_uv_path": None,
                "gt_c_crease_path": None,
            },
        ],
    }
    atomic_write_json(out_dir / "real_holdout_manifest.template.json", template_manifest)
    return sheets_manifest


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Clean-room 8-template Typst synthetic corpus & real-photo holdout sheet generator"
    )
    parser.add_argument(
        "--out",
        type=Path,
        default=None,
        help="Output directory (defaults to .direnv/datasets/typst-corpus or .direnv/datasets/real-holdout-sheets)",
    )
    parser.add_argument(
        "--count", type=int, default=None, help="Number of documents/sheets to emit"
    )
    parser.add_argument("--seed", type=int, default=20261213)
    parser.add_argument("--smoke-test", action="store_true", help="Compile smoke subset to PNG")
    parser.add_argument(
        "--real-holdout-sheets",
        action="store_true",
        help="Emit printable A4 CC0-1.0 holdout master sheets + flatbed GT metadata for real-photo A/B eval",
    )
    parser.add_argument(
        "--ppi",
        type=int,
        default=300,
        help="Flatbed reference PNG resolution for --real-holdout-sheets",
    )
    parser.add_argument("--no-compile", action="store_true", help="Skip Typst PNG/PDF compilation")
    parser.add_argument(
        "--resume",
        dest="resume",
        action="store_true",
        default=True,
        help="Skip already-verified docs (default)",
    )
    parser.add_argument(
        "--no-resume", dest="resume", action="store_false", help="Force regeneration of all docs"
    )
    parser.add_argument("--workers", type=int, default=min(16, max(4, (os.cpu_count() or 4))))
    parser.add_argument(
        "--font-path",
        type=str,
        default=None,
        help="Optional OS-path-separated font directories passed to Typst (defaults to TYPST_FONT_PATHS)",
    )
    args = parser.parse_args()

    typst_bin = shutil.which("typst")
    do_compile = not args.no_compile
    font_paths = resolve_font_paths(args.font_path)

    if args.real_holdout_sheets:
        out_dir = args.out or (repo_root() / ".direnv" / "datasets" / "real-holdout-sheets")
        sheet_count = args.count if args.count is not None else 24
        res = generate_real_holdout_sheets(
            out_dir,
            count=sheet_count,
            seed=args.seed,
            typst_bin=typst_bin,
            do_compile=do_compile,
            font_paths=font_paths,
            ppi=args.ppi,
        )
        print(
            f"Generated {res['sheet_count']} printable A4 CC0-1.0 holdout sheets "
            f"across {len(HOLDOUT_SHEET_CATEGORIES)} categories at {out_dir}"
        )
        return 0

    out_dir = args.out or (repo_root() / ".direnv" / "datasets" / "typst-corpus")
    out_dir.mkdir(parents=True, exist_ok=True)
    cleanup_stale_tmps(out_dir)

    count = args.count if args.count is not None else (8 if args.smoke_test else 32)
    manifest_path = out_dir / "provenance_manifest.json"

    cached_by_idx: dict[int, dict] = {}
    if args.resume and manifest_path.is_file():
        try:
            prev = json.loads(manifest_path.read_text(encoding="utf-8"))
            prev_items = prev.get("items", [])
            if (
                prev.get("seed") == args.seed
                and prev.get("schema_version") == CORPUS_SCHEMA_VERSION
            ):
                cached_by_idx = {int(it["doc_idx"]): it for it in prev_items if "doc_idx" in it}
                if len(prev_items) == count and all(
                    idx in cached_by_idx
                    and (out_dir / cached_by_idx[idx]["typ_relpath"]).is_file()
                    and (
                        not do_compile
                        or (
                            cached_by_idx[idx].get("png_relpath")
                            and (out_dir / cached_by_idx[idx]["png_relpath"]).is_file()
                        )
                    )
                    for idx in range(count)
                ):
                    print(
                        f"[corpus] Resumed O(1): {count} clean-room Typst documents verified at {out_dir}"
                    )
                    return 0
        except (OSError, json.JSONDecodeError, KeyError, TypeError, ValueError):
            cached_by_idx = {}

    if do_compile:
        if not typst_bin:
            raise RuntimeError("typst binary not found in PATH")
        verify_typst_fonts(typst_bin, font_paths)

    compile_cfg = CorpusCompileConfig(
        out_dir=out_dir,
        typst_bin=typst_bin,
        do_compile=do_compile,
        seed=args.seed,
        font_paths=font_paths,
        resume=args.resume,
    )
    with ThreadPoolExecutor(max_workers=max(1, args.workers)) as pool:
        manifest = list(
            pool.map(
                lambda idx: compile_one(idx, compile_cfg, cached_item=cached_by_idx.get(idx)),
                range(count),
            )
        )

    verify_provenance(manifest)
    payload = {
        "corpus": "MacroDoc-Synth3D-CC0",
        "schema_version": CORPUS_SCHEMA_VERSION,
        "seed": int(args.seed),
        "count": len(manifest),
        "templates": list(TEMPLATE_NAMES),
        "fonts": list(BUNDLED_FONTS),
        "items": manifest,
    }
    atomic_write_json(manifest_path, payload)
    print(f"Generated {len(manifest)} clean-room 8-template Typst documents at {out_dir}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
