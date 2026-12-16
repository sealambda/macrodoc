#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""4-Way Double-Blind Panel Packager.

Packages contender PDFs (Macrodoc, Genius Scan, vFlat Scan, optional Apple Notes)
into metadata-stripped 300 DPI full-page PNGs + 400% crease/gutter/glyph crop strips
with balanced per-document round-robin pairs and sealed UUID key mapping.
"""

from __future__ import annotations

import argparse
import csv
import hashlib
import itertools
import json
import random
import shutil
import subprocess
import sys
import tempfile
import uuid
from pathlib import Path
from typing import Any

from PIL import Image

from macrodoc_dev.bench.bench_metrics import strip_png_text_and_ancillary_chunks

DEFAULT_CONTENDERS = ("macrodoc", "genius_scan", "vflat_scan", "apple_notes")


def deterministic_uuid(name: str, salt: str) -> str:
    digest = hashlib.sha256(f"{salt}:{name}".encode()).digest()[:16]
    return str(uuid.UUID(bytes=digest, version=4))


def strip_png_text_chunks(png_path: Path) -> bytes:
    """Backward-compatible wrapper stripping all ancillary/text PNG chunks."""
    return strip_png_text_and_ancillary_chunks(png_path)


def build_400pct_crop_strip(full_png_path: Path, dest_strip_path: Path) -> None:
    """Creates a metadata-stripped 400% (4x pixel-exact) crease, gutter, and glyph crop strip."""
    with Image.open(full_png_path) as im:
        rgb = im.convert("RGB")
        w, h = rgb.size
        crop_w = max(48, min(160, w // 10))
        crop_h = max(48, min(160, h // 12))

        # 1. Crease strip (center-horizontal fold zone)
        c1_x0 = max(0, (w - crop_w) // 2)
        c1_y0 = max(0, int(h * 0.45) - crop_h // 2)
        crease = rgb.crop((c1_x0, c1_y0, min(w, c1_x0 + crop_w), min(h, c1_y0 + crop_h)))

        # 2. Gutter strip (vertical seam / midline)
        c2_x0 = max(0, int(w * 0.50) - crop_w // 2)
        c2_y0 = max(0, int(h * 0.25) - crop_h // 2)
        gutter = rgb.crop((c2_x0, c2_y0, min(w, c2_x0 + crop_w), min(h, c2_y0 + crop_h)))

        # 3. Glyph detail strip (upper body text)
        c3_x0 = max(0, int(w * 0.14))
        c3_y0 = max(0, int(h * 0.08))
        glyph = rgb.crop((c3_x0, c3_y0, min(w, c3_x0 + crop_w), min(h, c3_y0 + crop_h)))

        scale = 4  # 400% zoom with nearest-neighbor so no interpolation artifacts mask blur/ringing
        panels = [
            p.resize((p.width * scale, p.height * scale), Image.Resampling.NEAREST)
            for p in (crease, gutter, glyph)
        ]
        sep = 12
        strip_w = sum(p.width for p in panels) + sep * (len(panels) - 1)
        strip_h = max(p.height for p in panels)
        canvas = Image.new("RGB", (strip_w, strip_h), (210, 210, 210))
        x = 0
        for p in panels:
            canvas.paste(p, (x, 0))
            x += p.width + sep

    with tempfile.NamedTemporaryFile(suffix=".png", delete=False) as tf:
        tmp_png = Path(tf.name)
    try:
        canvas.save(tmp_png, format="PNG")
        dest_strip_path.write_bytes(strip_png_text_and_ancillary_chunks(tmp_png))
    finally:
        tmp_png.unlink(missing_ok=True)


def _render_pdf_pages_stripped(pdf_path: Path, tmp_dir: Path, prefix_tag: str) -> list[bytes]:
    pdftoppm_bin = shutil.which("pdftoppm")
    if not pdftoppm_bin:
        raise RuntimeError("pdftoppm binary not found in PATH")
    prefix = tmp_dir / prefix_tag
    res = subprocess.run(
        [pdftoppm_bin, "-png", "-r", "300", str(pdf_path), str(prefix)],
        capture_output=True,
        text=True,
        check=False,
    )
    if res.returncode != 0 or res.stderr.strip():
        raise RuntimeError(f"pdftoppm failed on {pdf_path}: {res.stderr}")
    rendered = sorted(tmp_dir.glob(f"{prefix_tag}-*.png"))
    if not rendered:
        raise RuntimeError(f"No rendered PNGs produced for {pdf_path}")
    out_bytes = [strip_png_text_and_ancillary_chunks(r) for r in rendered]
    for r in rendered:
        r.unlink(missing_ok=True)
    return out_bytes


def _collect_panel_docs(run_dir: Path, active_contenders: list[str]) -> list[tuple[str, str]]:
    gt_dir = run_dir / "ground_truth"
    if gt_dir.is_dir() and any(gt_dir.glob("*.json")):
        doc_records: list[tuple[str, str]] = []
        for gt_path in sorted(gt_dir.glob("*.json")):
            gt = json.loads(gt_path.read_text(encoding="utf-8"))
            doc_id = str(gt["doc_id"])
            cat = str(gt.get("category", doc_id.split("_", 1)[0]))
            if all((run_dir / c / f"{doc_id}.pdf").is_file() for c in active_contenders):
                doc_records.append((doc_id, cat))
        return doc_records

    stems = sorted({p.stem for p in (run_dir / active_contenders[0]).glob("*.pdf")})
    return [
        (st, st.split("_", 1)[0])
        for st in stems
        if all((run_dir / c / f"{st}.pdf").is_file() for c in active_contenders)
    ]


def _build_balanced_pairs(
    active_contenders: list[str],
    per_doc_items: list[tuple[str, str, dict[str, str]]],
    sealed_key: dict[str, dict[str, str]],
    salt: str,
) -> list[dict[str, str]]:
    raw_pairs: list[dict[str, str]] = []
    pair_combos = list(itertools.combinations(active_contenders, 2))
    for d_idx, (doc_id, category, cmap) in enumerate(per_doc_items):
        for p_idx, (c1, c2) in enumerate(pair_combos):
            left, right = (c1, c2) if (d_idx + p_idx) % 2 == 0 else (c2, c1)
            bid_a = cmap[left]
            bid_b = cmap[right]
            raw_pairs.append(
                {
                    "doc_id": doc_id,
                    "category": category,
                    "blind_id_a": bid_a,
                    "blind_id_b": bid_b,
                    "full_png_a": sealed_key[bid_a]["blind_png"],
                    "full_png_b": sealed_key[bid_b]["blind_png"],
                    "crop_strip_a": sealed_key[bid_a]["crop_strip_png"],
                    "crop_strip_b": sealed_key[bid_b]["crop_strip_png"],
                }
            )

    rng = random.Random(hashlib.sha256(salt.encode()).hexdigest())  # noqa: S311  # deterministic non-crypto pair shuffle
    rng.shuffle(raw_pairs)
    return raw_pairs


def package_four_way_panel(
    run_dir: Path,
    out_dir: Path,
    salt: str = "macrodoc-phase2-panel",
    contenders: tuple[str, ...] = DEFAULT_CONTENDERS,
) -> dict[str, Any]:
    """Builds balanced per-doc round-robin pairs across available contenders in run_dir."""
    active_contenders = [
        c for c in contenders if (run_dir / c).is_dir() and any((run_dir / c).glob("*.pdf"))
    ]
    if len(active_contenders) < 2:
        raise RuntimeError(
            f"Need >= 2 contender PDF directories under {run_dir}; found {active_contenders}"
        )

    doc_records = _collect_panel_docs(run_dir, active_contenders)
    if not doc_records:
        raise RuntimeError(
            f"No matching documents found across contenders {active_contenders} in {run_dir}"
        )

    png_dir = out_dir / "blind_pngs"
    crop_dir = out_dir / "crop_strips_400pct"
    png_dir.mkdir(parents=True, exist_ok=True)
    crop_dir.mkdir(parents=True, exist_ok=True)

    sealed_key: dict[str, dict[str, str]] = {}
    per_doc_items: list[tuple[str, str, dict[str, str]]] = []

    with tempfile.TemporaryDirectory() as tmpdir:
        tmp_path = Path(tmpdir)
        for doc_id, category in doc_records:
            page_map_by_contender: dict[str, list[str]] = {}
            for contender in active_contenders:
                pdf_path = run_dir / contender / f"{doc_id}.pdf"
                pages_bytes = _render_pdf_pages_stripped(
                    pdf_path, tmp_path, f"{contender}_{doc_id}"
                )
                bids: list[str] = []
                for p_idx, clean_bytes in enumerate(pages_bytes, start=1):
                    uid = deterministic_uuid(f"{contender}:{doc_id}#p{p_idx}", salt)
                    dest_png = png_dir / f"{uid}.png"
                    dest_png.write_bytes(clean_bytes)
                    dest_crop = crop_dir / f"{uid}_400pct.png"
                    build_400pct_crop_strip(dest_png, dest_crop)
                    sealed_key[uid] = {
                        "blind_id": uid,
                        "contender": contender,
                        "doc_id": doc_id,
                        "category": category,
                        "source_pdf": str(pdf_path.relative_to(run_dir)),
                        "page": str(p_idx),
                        "blind_png": f"blind_pngs/{dest_png.name}",
                        "crop_strip_png": f"crop_strips_400pct/{dest_crop.name}",
                    }
                    bids.append(uid)
                page_map_by_contender[contender] = bids
            per_doc_items.append(
                (doc_id, category, {c: page_map_by_contender[c][0] for c in active_contenders})
            )

    raw_pairs = _build_balanced_pairs(active_contenders, per_doc_items, sealed_key, salt)

    sheet_path = out_dir / "bradley_terry_sheet.csv"
    with sheet_path.open("w", encoding="utf-8", newline="") as f:
        writer = csv.writer(f)
        writer.writerow(
            [
                "pair_id",
                "doc_id",
                "category",
                "blind_id_a",
                "blind_id_b",
                "full_png_a",
                "full_png_b",
                "crop_strip_a",
                "crop_strip_b",
                "rater_choice_a_or_b_or_tie",
                "notes",
            ]
        )
        for idx, row in enumerate(raw_pairs, start=1):
            writer.writerow(
                [
                    f"PAIR_{idx:04d}",
                    row["doc_id"],
                    row["category"],
                    row["blind_id_a"],
                    row["blind_id_b"],
                    row["full_png_a"],
                    row["full_png_b"],
                    row["crop_strip_a"],
                    row["crop_strip_b"],
                    "",
                    "",
                ]
            )

    key_payload = {
        "contenders": active_contenders,
        "doc_count": len(per_doc_items),
        "pair_count": len(raw_pairs),
        "items": list(sealed_key.values()),
    }
    (out_dir / "sealed_key_map.json").write_text(
        json.dumps(key_payload, indent=2), encoding="utf-8"
    )
    return key_payload


def package_blind_panel(input_dir: Path, out_dir: Path, salt: str) -> int:
    """Legacy single-directory Phase 0 mode preserved for compatibility."""
    pdfs = sorted(input_dir.glob("*.pdf"))
    if not pdfs:
        print(f"ERROR: No PDF files found in {input_dir}", file=sys.stderr)
        return 1

    png_dir = out_dir / "blind_pngs"
    png_dir.mkdir(parents=True, exist_ok=True)
    sealed_key: list[dict[str, str]] = []
    with tempfile.TemporaryDirectory() as tmpdir:
        tmp_path = Path(tmpdir)
        for idx, pdf in enumerate(pdfs):
            pages_bytes = _render_pdf_pages_stripped(pdf, tmp_path, f"item_{idx}")
            for page_i, clean_bytes in enumerate(pages_bytes, start=1):
                uid = deterministic_uuid(f"{pdf.name}#p{page_i}", salt)
                dest = png_dir / f"{uid}.png"
                dest.write_bytes(clean_bytes)
                sealed_key.append(
                    {
                        "blind_id": uid,
                        "blind_png": dest.name,
                        "source_pdf": pdf.name,
                        "page": str(page_i),
                    }
                )

    (out_dir / "sealed_key_map.json").write_text(
        json.dumps({"items": sealed_key}, indent=2), encoding="utf-8"
    )
    with (out_dir / "bradley_terry_sheet.csv").open("w", encoding="utf-8", newline="") as f:
        writer = csv.writer(f)
        writer.writerow(
            ["pair_id", "blind_id_a", "blind_id_b", "rater_choice_a_or_b_or_tie", "notes"]
        )
        for i in range(0, len(sealed_key) - 1, 2):
            writer.writerow(
                [
                    f"PAIR_{i // 2 + 1:03d}",
                    sealed_key[i]["blind_id"],
                    sealed_key[i + 1]["blind_id"],
                    "",
                    "",
                ]
            )

    print(f"Packaged {len(sealed_key)} metadata-stripped 300 DPI PNGs into {out_dir}")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Package 4-way double-blind Bradley-Terry panel assets"
    )
    parser.add_argument(
        "--run-dir",
        type=Path,
        default=None,
        help="Benchmark run directory with contender PDF subdirs",
    )
    parser.add_argument(
        "--input-dir", type=Path, default=None, help="Legacy flat PDF directory mode"
    )
    parser.add_argument("--out-dir", type=Path, required=True)
    parser.add_argument("--salt", type=str, default="macrodoc-phase2-panel")
    args = parser.parse_args()

    if args.run_dir is not None:
        res = package_four_way_panel(args.run_dir, args.out_dir, args.salt)
        print(
            f"Packaged {len(res['items'])} metadata-stripped 300 DPI PNGs + 400% crop strips "
            f"({res['pair_count']} balanced pairs across {res['contenders']}) into {args.out_dir}"
        )
        return 0
    if args.input_dir is not None:
        return package_blind_panel(args.input_dir, args.out_dir, args.salt)
    parser.error("Either --run-dir or --input-dir is required")
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
