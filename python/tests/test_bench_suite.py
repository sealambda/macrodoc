#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Unit tests for the C1-C8 torture benchmark, blind packager, and Bradley-Terry ranker."""

from __future__ import annotations

import csv
import json
import math
import random
import shutil
import struct
import subprocess
import tempfile
import unittest
import zlib
from collections import Counter
from pathlib import Path

import numpy as np
import zxingcpp
from PIL import Image, ImageDraw, ImageFilter

from macrodoc_dev.bench.barcode_svg import (
    encode_barcode_svg,
    gs1_mod10_check_digit,
    icao9303_check_digit,
    make_ean13,
    make_iban,
    make_icao_td3_mrz,
    make_itf14,
)
from macrodoc_dev.bench.bench_metrics import (
    PNG_SIGNATURE,
    audit_critical_fields,
    compute_aspect_error_pct,
    compute_cer_wer,
    list_png_chunks,
    measure_baseline_rms_px,
    measure_slanted_edge_mtf50,
    median_and_p95,
    strip_png_text_and_ancillary_chunks,
)
from macrodoc_dev.bench.blind_panel_packager import package_four_way_panel
from macrodoc_dev.bench.score_bradley_terry import (
    fit_davidson_bradley_terry,
    score_bradley_terry_report,
)


def _make_png_chunk(ctype: bytes, payload: bytes) -> bytes:
    crc = zlib.crc32(ctype + payload) & 0xFFFFFFFF
    return struct.pack(">I", len(payload)) + ctype + payload + struct.pack(">I", crc)


def _inject_png_metadata(png_bytes: bytes) -> bytes:
    """Inserts tEXt, zTXt, and iTXt chunks immediately after IHDR."""
    assert png_bytes.startswith(PNG_SIGNATURE)
    ihdr_len = int.from_bytes(png_bytes[8:12], "big")
    split = 8 + 12 + ihdr_len
    injected = (
        _make_png_chunk(b"tEXt", b"Software\x00LeakyContenderName")
        + _make_png_chunk(b"zTXt", b"Comment\x00\x00" + zlib.compress(b"SecretTag"))
        + _make_png_chunk(b"iTXt", b"Author\x00\x00\x00\x00\x00ContenderX")
    )
    return png_bytes[:split] + injected + png_bytes[split:]


class BenchSuiteTests(unittest.TestCase):
    def test_cer_wer_and_percentiles(self) -> None:
        cer, wer = compute_cer_wer("abcd", "abxd")
        assert abs(cer - 0.25) < 1e-6
        assert abs(wer - 1.0) < 1e-6

        cer2, wer2 = compute_cer_wer("one   two\nthree", "one four three")
        assert abs(wer2 - 1.0 / 3.0) < 1e-6
        assert cer2 < 0.35

        med, p95 = median_and_p95([10.0, 20.0, 30.0, 40.0, 50.0])
        assert abs(med - 30.0) < 1e-6
        assert abs(p95 - 48.0) < 1e-6

    def test_aspect_error_math(self) -> None:
        # 2481x3508 is 300 DPI A4 (210x297 mm) -> < 0.05% error
        err = compute_aspect_error_pct(2481, 3508, 210.0, 297.0)
        assert err < 0.05

        # Square 2000x2000 vs A4 (aspect 210/297 = 0.70707) -> |1 - 0.70707| / 0.70707 * 100 = 41.428%
        err_sq = compute_aspect_error_pct(2000, 2000, 210.0, 297.0)
        assert abs(err_sq - (297.0 / 210.0 - 1.0) * 100.0) < 1e-2

    def test_baseline_rms_straight_vs_warped(self) -> None:
        w, h = 1200, 1600
        w_mm, h_mm = 101.6, 135.4667  # exact 300 DPI dimensions
        anchors = [{"line_id": "L1", "y_mm": 67.7333, "x0_mm": 10.0, "x1_mm": 90.0}]

        # Flat horizontal bar at y=800
        flat = Image.new("L", (w, h), 255)
        draw = ImageDraw.Draw(flat)
        draw.rectangle([100, 794, 1100, 806], fill=10)
        rms_flat = measure_baseline_rms_px(flat, anchors, w_mm, h_mm)
        assert rms_flat is not None
        assert rms_flat < 0.25

        # Blank page with no ink slices must return None (never silent 0.0)
        blank = Image.new("L", (w, h), 255)
        assert measure_baseline_rms_px(blank, anchors, w_mm, h_mm) is None

        # Sinusoidal warp with amplitude 5.0 px
        warped = Image.new("L", (w, h), 255)
        w_draw = ImageDraw.Draw(warped)
        for x in range(100, 1100):
            dy = 5.0 * math.sin(2.0 * math.pi * (x - 100) / 1000.0)
            y_mid = round(800 + dy)
            w_draw.line([(x, y_mid - 6), (x, y_mid + 6)], fill=10)
        rms_warped = measure_baseline_rms_px(warped, anchors, w_mm, h_mm)
        assert rms_warped is not None
        assert rms_warped > 2.5
        assert rms_warped < 4.5

    def test_audit_critical_fields_detects_corrupted_digits_and_abstentions(self) -> None:
        iban = make_iban("DE", "370400440532013000")
        ean = make_ean13("400638133393")
        mrz1, mrz2 = make_icao_td3_mrz(
            "X50010000", "UTO", "850412", "M", "311231", "SPECIMEN", "TESTER01"
        )
        fields = [
            {"field": "invoice_id", "kind": "identifier", "value": "TAX-2026-1001"},
            {"field": "date_iso", "kind": "iso_date", "value": "2026-05-12"},
            {"field": "iban", "kind": "iban", "value": iban},
            {"field": "total_amount", "kind": "money", "value": "178.50"},
            {"field": "mrz_line1", "kind": "mrz", "value": mrz1},
            {"field": "mrz_line2", "kind": "mrz", "value": mrz2},
            {"field": "ean13", "kind": "identifier", "value": ean},
        ]

        # Exact match -> 100% precision, 0 hallucinated
        exact_text = (
            f"Statutory Tax Statement - TAX-2026-1001\n"
            f"Filing Date: 2026-05-12\n"
            f"Settlement IBAN: {iban}\n"
            f"104 Total Payable Assessment 178.50\n"
            f"{mrz1}\n"
            f"{mrz2}\n"
            f"EAN-13: {ean}\n"
        )
        exact_res = audit_critical_fields(fields, exact_text)
        assert exact_res["matched_count"] == 7
        assert exact_res["hallucinated_count"] == 0
        assert exact_res["abstained_count"] == 0
        assert exact_res["precision_pct"] == 100.0

        # Corrupted digits in invoice_id, date_iso, total_amount, mrz_line2, and ean13; iban abstained
        corrupted_mrz2 = mrz2[:-1] + ("9" if mrz2[-1] != "9" else "8")
        corrupted_ean = ean[:-1] + ("9" if ean[-1] != "9" else "8")
        corrupted_text = (
            f"Statutory Tax Statement - TAX-2026-1009\n"
            f"Filing Date: 2026-05-18\n"
            f"104 Total Payable Assessment 178.58\n"
            f"{mrz1}\n"
            f"{corrupted_mrz2}\n"
            f"EAN-13: {corrupted_ean}\n"
        )
        bad_res = audit_critical_fields(fields, corrupted_text)
        assert bad_res["matched_count"] == 1  # mrz_line1 only
        assert bad_res["abstained_count"] == 1  # iban missing
        assert bad_res["hallucinated_count"] == 5
        assert bad_res["precision_pct"] < 100.0
        assert abs(bad_res["precision_pct"] - 100.0 * 1 / 6) < 1e-4

    def test_mtf50_crisp_vs_blurred_slanted_edge(self) -> None:
        w, h = 200, 200
        yy, xx = np.mgrid[0:h, 0:w].astype(np.float64)
        # 5.71 deg slanted edge: x_edge(y) = 100 + 0.1 * (y - 100)
        dist = xx - (100.0 + 0.1 * (yy - 100.0))
        # Crisp anti-aliased edge (0.6 px transition)
        crisp_arr = np.clip(128.0 + 110.0 * np.tanh(dist / 0.6), 10, 245).astype(np.uint8)
        crisp_img = Image.fromarray(crisp_arr, mode="L")
        mtf_crisp = measure_slanted_edge_mtf50(crisp_img, [0.1, 0.1, 0.9, 0.9])
        assert mtf_crisp > 0.35

        blurred_img = crisp_img.filter(ImageFilter.GaussianBlur(radius=1.6))
        mtf_blur = measure_slanted_edge_mtf50(blurred_img, [0.1, 0.1, 0.9, 0.9])
        assert mtf_blur < 0.22
        assert mtf_crisp > mtf_blur * 1.8

    def test_check_digits(self) -> None:
        assert make_ean13("400638133393") == "4006381333931"
        itf = make_itf14("1001234567890")
        assert len(itf) == 14
        assert itf[-1] == gs1_mod10_check_digit(itf[:13])

        iban = make_iban("DE", "370400440532013000")
        assert iban == "DE89370400440532013000"

        m1, m2 = make_icao_td3_mrz(
            "L898902C3", "UTO", "740812", "F", "120415", "ERIKSSON", "ANNA MARIA"
        )
        assert len(m1) == 44
        assert len(m2) == 44
        assert m2[9] == icao9303_check_digit("L898902C3")

    def test_barcode_svgs_decode_to_their_payload(self) -> None:
        typst_bin = shutil.which("typst")
        if not typst_bin:
            self.skipTest("typst not in PATH")

        for symbology, payload, expected_format in (
            ("EAN_13", make_ean13("400638133393"), zxingcpp.BarcodeFormat.EAN13),
            ("CODE_128", "MDOC-TEST-128", zxingcpp.BarcodeFormat.Code128),
            ("ITF", make_itf14("1001234567890"), zxingcpp.BarcodeFormat.ITF),
            ("QR_CODE", "https://macrodoc.local/test", zxingcpp.BarcodeFormat.QRCode),
            ("DATA_MATRIX", "DM-TEST-001", zxingcpp.BarcodeFormat.DataMatrix),
            ("PDF_417", "PDF417|TEST|001", zxingcpp.BarcodeFormat.PDF417),
        ):
            with self.subTest(symbology), tempfile.TemporaryDirectory() as td:
                root = Path(td)
                (root / "barcode.svg").write_text(
                    encode_barcode_svg(symbology, payload), encoding="utf-8"
                )
                (root / "page.typ").write_text(
                    "#set page(width: auto, height: auto, margin: 0mm)\n"
                    '#image("barcode.svg", width: 80mm)\n',
                    encoding="utf-8",
                )
                subprocess.run(
                    [typst_bin, "compile", "--ppi", "300", "page.typ", "page.png"],
                    cwd=root,
                    check=True,
                    capture_output=True,
                )
                with Image.open(root / "page.png") as page:
                    decoded = zxingcpp.read_barcodes(page)
                assert [(b.format, b.text) for b in decoded] == [(expected_format, payload)]

    def test_png_chunk_stripping_zero_leakage(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            p = Path(td)
            raw_png = p / "sample.png"
            Image.new("RGB", (64, 64), (240, 240, 240)).save(raw_png, format="PNG")
            dirty_bytes = _inject_png_metadata(raw_png.read_bytes())
            dirty_chunks = set(list_png_chunks(dirty_bytes))
            assert {b"tEXt", b"zTXt", b"iTXt"}.issubset(dirty_chunks)

            dirty_png = p / "dirty.png"
            dirty_png.write_bytes(dirty_bytes)
            stripped = strip_png_text_and_ancillary_chunks(dirty_png)
            clean_chunks = set(list_png_chunks(stripped))
            assert clean_chunks & {b"tEXt", b"zTXt", b"iTXt"} == set()
            assert {b"IHDR", b"IDAT", b"IEND"}.issubset(clean_chunks)

    def test_blind_panel_packager_balanced_pairs_and_zero_metadata(self) -> None:
        typst_bin = shutil.which("typst")
        if not typst_bin:
            self.skipTest("typst not in PATH")

        contenders = ("contender_alpha", "contender_beta", "contender_gamma", "contender_delta")
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            run_dir = root / "run"
            gt_dir = run_dir / "ground_truth"
            gt_dir.mkdir(parents=True)
            for c in contenders:
                (run_dir / c).mkdir(parents=True)

            # Compile 4 minimal clean-room PDFs using Typst (with Producer metadata inside PDF)
            for d_idx in range(1, 5):
                doc_id = f"C1_{d_idx:02d}"
                (gt_dir / f"{doc_id}.json").write_text(
                    json.dumps({"doc_id": doc_id, "category": "C1"}), encoding="utf-8"
                )
                for c in contenders:
                    typ = root / f"{c}_{doc_id}.typ"
                    typ.write_text(
                        f'#set page(width: 100mm, height: 120mm)\n#set text(font: "New Computer Modern")\n= {doc_id} {c}\n',
                        encoding="utf-8",
                    )
                    subprocess.run(
                        [
                            typst_bin,
                            "compile",
                            "--ignore-system-fonts",
                            str(typ),
                            str(run_dir / c / f"{doc_id}.pdf"),
                        ],
                        check=True,
                        capture_output=True,
                    )

            out_dir = root / "panel"
            res = package_four_way_panel(
                run_dir, out_dir, salt="unit-test-salt", contenders=contenders
            )
            # 4 docs * C(4, 2)=6 pairs = 24 balanced pairs
            assert res["pair_count"] == 24

            # Verify zero tEXt/zTXt/iTXt chunks on EVERY full PNG and 400% crop strip
            all_pngs = list((out_dir / "blind_pngs").glob("*.png")) + list(
                (out_dir / "crop_strips_400pct").glob("*.png")
            )
            assert len(all_pngs) == 4 * 4 * 2
            for png in all_pngs:
                chunks = set(list_png_chunks(png.read_bytes()))
                assert chunks & {b"tEXt", b"zTXt", b"iTXt"} == set(), (
                    f"Metadata chunk leaked in {png}"
                )

            # Verify exact balanced left/right & opponent pairing counts
            key_by_id = {it["blind_id"]: it["contender"] for it in res["items"]}
            left_counts: Counter[str] = Counter()
            right_counts: Counter[str] = Counter()
            pair_counts: Counter[tuple[str, str]] = Counter()
            with (out_dir / "bradley_terry_sheet.csv").open("r", encoding="utf-8") as f:
                rows = list(csv.DictReader(f))
            assert len(rows) == 24
            for row in rows:
                ca = key_by_id[row["blind_id_a"]]
                cb = key_by_id[row["blind_id_b"]]
                assert ca != cb
                left_counts[ca] += 1
                right_counts[cb] += 1
                pair_counts[tuple(sorted((ca, cb)))] += 1

            for c in contenders:
                assert left_counts[c] == 6
                assert right_counts[c] == 6
            for pair_cnt in pair_counts.values():
                assert pair_cnt == 4

    def test_bradley_terry_known_ranking_recovery(self) -> None:
        rng = random.Random(42)  # noqa: S311  # deterministic non-crypto test RNG
        true_pi = {"Alpha": 8.0, "Beta": 3.0, "Gamma": 1.2, "Delta": 0.4}
        nu_true = 0.3
        contenders = list(true_pi.keys())
        categories = ("C1", "C2", "C3", "C4", "C5", "C6", "C7", "C8")

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            items = []
            blind_of = {}
            for cat in categories:
                for doc_n in range(1, 3):
                    doc_id = f"{cat}_{doc_n:02d}"
                    for c in contenders:
                        bid = f"{doc_id}_{c}"
                        items.append(
                            {"blind_id": bid, "contender": c, "doc_id": doc_id, "category": cat}
                        )
                        blind_of[(doc_id, c)] = bid

            key_path = root / "sealed_key_map.json"
            key_path.write_text(json.dumps({"items": items}), encoding="utf-8")

            sheet_path = root / "bradley_terry_sheet.csv"
            with sheet_path.open("w", encoding="utf-8", newline="") as f:
                writer = csv.writer(f)
                writer.writerow(
                    [
                        "pair_id",
                        "doc_id",
                        "category",
                        "blind_id_a",
                        "blind_id_b",
                        "rater_choice_a_or_b_or_tie",
                        "notes",
                    ]
                )
                pid = 1
                # Repeat 4 raters per pair across 16 docs -> 4 * 16 * 6 = 384 comparisons
                for _rater in range(4):
                    for cat in categories:
                        for doc_n in range(1, 3):
                            doc_id = f"{cat}_{doc_n:02d}"
                            for i in range(len(contenders)):
                                for j in range(i + 1, len(contenders)):
                                    ca, cb = contenders[i], contenders[j]
                                    pa, pb = true_pi[ca], true_pi[cb]
                                    denom = pa + pb + nu_true * math.sqrt(pa * pb)
                                    u = rng.random()
                                    if u < pa / denom:
                                        choice = "a"
                                    elif u < (pa + pb) / denom:
                                        choice = "b"
                                    else:
                                        choice = "tie"
                                    writer.writerow(
                                        [
                                            f"PAIR_{pid:04d}",
                                            doc_id,
                                            cat,
                                            blind_of[(doc_id, ca)],
                                            blind_of[(doc_id, cb)],
                                            choice,
                                            "",
                                        ]
                                    )
                                    pid += 1

            report = score_bradley_terry_report([sheet_path], key_path, n_bootstrap=1000, seed=99)
            ov = report["overall"]
            assert ov["ranking"] == ["Alpha", "Beta", "Gamma", "Delta"]
            assert ov["n_bootstrap"] == 1000
            assert ov["tie_nu"] > 0.05
            for name in contenders:
                r = ov["ratings"][name]
                lo, hi = r["elo_ci95"]
                assert lo <= r["elo"]
                assert hi >= r["elo"]
            assert set(report["per_category"].keys()) == set(categories)

        # Direct Davidson MLE sanity check on pure deterministic graph
        det = [{"contender_a": "X", "contender_b": "Y", "outcome": "a"} for _ in range(9)] + [
            {"contender_a": "X", "contender_b": "Y", "outcome": "b"}
        ]
        fit = fit_davidson_bradley_terry(det)
        assert fit["pi"]["X"] > fit["pi"]["Y"] * 5.0


if __name__ == "__main__":
    unittest.main(verbosity=2)
