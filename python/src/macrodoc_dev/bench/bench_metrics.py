#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Shared deterministic metrics & PNG chunk-audit utilities for Macrodoc benchmarks."""

from __future__ import annotations

import math
import re
import statistics
from collections.abc import Sequence
from pathlib import Path

import numpy as np
from PIL import Image

PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"
CRITICAL_PNG_CHUNKS = {b"IHDR", b"PLTE", b"tRNS", b"IDAT", b"IEND"}
FORBIDDEN_TEXT_CHUNKS = {b"tEXt", b"zTXt", b"iTXt"}


def normalize_ws(text: str) -> str:
    return re.sub(r"\s+", " ", text.strip())


def levenshtein_distance(seq_a: Sequence[str] | str, seq_b: Sequence[str] | str) -> int:
    """Two-row Levenshtein edit distance."""
    if len(seq_a) < len(seq_b):
        seq_a, seq_b = seq_b, seq_a
    if not seq_b:
        return len(seq_a)
    prev = list(range(len(seq_b) + 1))
    for i, ca in enumerate(seq_a, start=1):
        curr = [i]
        for j, cb in enumerate(seq_b, start=1):
            cost = 0 if ca == cb else 1
            curr.append(min(curr[j - 1] + 1, prev[j] + 1, prev[j - 1] + cost))
        prev = curr
    return prev[-1]


def compute_cer_wer(reference: str, hypothesis: str) -> tuple[float, float]:
    """Computes normalized CER and WER against UTF-8 ground truth."""
    ref_norm = normalize_ws(reference)
    hyp_norm = normalize_ws(hypothesis)
    if not ref_norm:
        cer = 0.0 if not hyp_norm else 1.0
        wer = 0.0 if not hyp_norm else 1.0
        return cer, wer
    cer = levenshtein_distance(ref_norm, hyp_norm) / max(1, len(ref_norm))
    ref_words = ref_norm.split()
    hyp_words = hyp_norm.split()
    wer = levenshtein_distance(ref_words, hyp_words) / max(1, len(ref_words))
    return cer, wer


def percentile(values: Sequence[float], pct: float) -> float:
    """Linear-interpolated percentile in [0, 100]."""
    if not values:
        return 0.0
    ordered = sorted(float(v) for v in values)
    if len(ordered) == 1:
        return ordered[0]
    rank = (pct / 100.0) * (len(ordered) - 1)
    lo = math.floor(rank)
    hi = min(len(ordered) - 1, lo + 1)
    frac = rank - lo
    return ordered[lo] * (1.0 - frac) + ordered[hi] * frac


def median_and_p95(values: Sequence[float]) -> tuple[float, float]:
    if not values:
        return 0.0, 0.0
    return float(statistics.median(values)), percentile(values, 95.0)


def compute_aspect_error_pct(
    width_px: int, height_px: int, width_mm: float, height_mm: float
) -> float:
    """Computes physical aspect-ratio percentage error."""
    if width_px <= 0 or height_px <= 0 or width_mm <= 0.0 or height_mm <= 0.0:
        raise ValueError("Dimensions must be positive")
    expected_aspect = width_mm / height_mm
    actual_aspect = width_px / height_px
    return abs(actual_aspect - expected_aspect) / expected_aspect * 100.0


def _contains_exact_field_value(
    observed_text: str,
    compact_obs: str,
    val: str,
    fkind: str,
) -> bool:
    if not val:
        return False
    if val[0].isdigit():
        prefix_guard = r"(?<!\d)"
    elif val[0].isalpha():
        prefix_guard = r"(?<![0-9A-Za-z])"
    else:
        prefix_guard = ""

    if fkind == "mrz":
        suffix_guard = r"(?![0-9A-Z<])"
    elif val[-1].isdigit():
        suffix_guard = r"(?!\d)"
    elif val[-1].isalpha():
        suffix_guard = r"(?![0-9A-Za-z])"
    else:
        suffix_guard = ""

    pat = re.compile(prefix_guard + re.escape(val) + suffix_guard)
    return bool(pat.search(observed_text) or pat.search(compact_obs))


_ID_LABEL_MAP = {
    "invoice_id": r"(?:INVOICE(?:\s+NO|\s+ID)?|TAX\s+STATEMENT)",
    "manifest_id": r"(?:MANIFEST(?:\s+NO|\s+ID)?)",
    "receipt_id": r"(?:RECEIPT(?:\s+NO|\s+ID)?)",
    "document_number": r"(?:DOCUMENT\s+NO|PASSPORT\s+NO)",
    "card_id": r"(?:CARD\s+(?:NO|ID)|DOCUMENT\s+NO)",
    "reference_id": r"(?:REFERENCE(?:\s+NO|\s+ID)?|CORRESPONDENCE)",
    "edition_id": r"(?:EDITION(?:\s+ID)?|MONOGRAPH)",
    "sheet_id": r"(?:SHEET(?:\s+ID)?)",
    "chart_id": r"(?:CHART(?:\s+ID)?|FORENSIC\s+CLAUSE)",
}


def _has_corrupted_money(fname: str, val: str, observed_text: str, compact_obs: str) -> bool:
    if fname == "declared_value":
        label_pat = r"(?:DECLARED\s+VALUE)"
    elif fname == "settlement_sum":
        label_pat = r"(?:SETTLEMENT\s+SUM|AUTHORIZED\s+SETTLEMENT(?:\s+SUM)?|SETTLEMENT)"
    else:
        label_pat = (
            r"(?:TOTAL\s+PAYABLE(?:\s+ASSESSMENT)?|TOTAL\s+DUE(?:\s*\([A-Z]{3}\))?|"
            r"TOTAL\s+AMOUNT|AMOUNT\s+DUE|(?<!SUB)TOTAL|PAYABLE)"
        )
    money_pats = (
        re.compile(
            rf"{label_pat}\b[^0-9\n]{{0,32}}([$€£]?\s*-?\d[\d,]*\.\d{{2}})(?!\d)", re.IGNORECASE
        ),
        re.compile(
            r"(?:(?<!SUB)TOTAL|AMOUNT|SETTLEMENT(?:\s+SUM)?|DECLARED\s+VALUE|PAYABLE)\b"
            r"[^0-9\n]{0,24}([$€£]?\s*-?\d[\d,]*\.\d{2})(?!\d)",
            re.IGNORECASE,
        ),
    )
    for pat in money_pats:
        for src in (observed_text, compact_obs):
            if any(re.sub(r"[$€£,\s]", "", m.group(1)) != val for m in pat.finditer(src)):
                return True
    return False


def _has_corrupted_iso_date(val: str, observed_text: str, compact_obs: str) -> bool:
    iso_pat = re.compile(
        r"(?<!\d)(?:19|20|21)\d{2}[-/](?:0[1-9]|1[0-2])[-/](?:0[1-9]|[12]\d|3[01])(?!\d)"
    )
    if any(m.group(0) != val for m in iso_pat.finditer(compact_obs)):
        return True
    date_label_pat = re.compile(
        r"(?:DATE|ISSUED|FILING|DISPATCH|EFFECTIVE|CALIBRATION)\b[^0-9\n]{0,20}"
        r"(\d{4}[-/]\d{2}[-/]\d{2}|\d{2}[-/]\d{2}[-/]\d{4})(?!\d)",
        re.IGNORECASE,
    )
    return any(
        m.group(1) != val
        for src in (observed_text, compact_obs)
        for m in date_label_pat.finditer(src)
    )


def _has_corrupted_iban(val: str, observed_text: str, compact_obs: str) -> bool:
    iban_pat = re.compile(r"\b[A-Z]{2}\d{2}[A-Z0-9]{10,30}\b")
    if any(m.group(0) != val for m in iban_pat.finditer(compact_obs)):
        return True
    iban_lbl = re.compile(r"\bIBAN\s*[:\-]?\s*([A-Z]{2}[A-Z0-9 ]{11,36})", re.IGNORECASE)
    for m in iban_lbl.finditer(observed_text):
        cand = re.sub(r"\s+", "", m.group(1)).upper()
        if any(ch.isdigit() for ch in cand) and cand != val:
            return True
    return False


def _has_corrupted_mrz(fname: str, val: str, compact_obs: str) -> bool:
    if fname == "mrz_line1":
        return any(m.group(0) != val for m in re.finditer(r"P<[A-Z0-9<]{18,}", compact_obs))
    if fname == "mrz_line2":
        for m in re.finditer(r"[A-Z0-9<]{20,}", compact_obs):
            cand = m.group(0)
            if (
                "<" in cand
                and not cand.startswith("P<")
                and sum(c.isdigit() for c in cand) >= 4
                and cand != val
            ):
                return True
        return False
    return any(
        "<" in m.group(0) and m.group(0) != val for m in re.finditer(r"[A-Z0-9<]{20,}", compact_obs)
    )


def _has_corrupted_gtin(fname: str, val: str, compact_obs: str) -> bool:
    if (fname == "ean13" or len(val) == 13) and (
        any(m.group(0) != val for m in re.finditer(r"(?<!\d)\d{13}(?!\d)", compact_obs))
        or any(
            m.group(1) != val
            for m in re.finditer(
                r"\bEAN[- ]?13\s*[:\-]?\s*(\d{8,14})\b", compact_obs, re.IGNORECASE
            )
        )
    ):
        return True
    return (fname == "itf14" or len(val) == 14) and (
        any(m.group(0) != val for m in re.finditer(r"(?<!\d)\d{14}(?!\d)", compact_obs))
        or any(
            m.group(1) != val
            for m in re.finditer(
                r"\bITF[- ]?14\s*[:\-]?\s*(\d{8,15})\b", compact_obs, re.IGNORECASE
            )
        )
    )


def _has_corrupted_identifier(fname: str, val: str, observed_text: str, compact_obs: str) -> bool:
    hyph_match = re.match(r"^([A-Z]{2,6})-", val)
    if hyph_match:
        prefix = re.escape(hyph_match.group(1))
        if any(
            m.group(0) != val
            for m in re.finditer(rf"\b{prefix}-[A-Z0-9-]*\d[A-Z0-9-]*\b", compact_obs)
        ):
            return True
    alpha_num_match = re.match(r"^([A-Z]+)\d{4,}$", val)
    if alpha_num_match:
        prefix = re.escape(alpha_num_match.group(1))
        if any(m.group(0) != val for m in re.finditer(rf"\b{prefix}\d{{4,}}\b", compact_obs)):
            return True
    lbl = _ID_LABEL_MAP.get(fname)
    if lbl is None:
        return False
    pat = re.compile(
        rf"{lbl}\b[^A-Z0-9\n]{{0,20}}([A-Z0-9][A-Z0-9-]*\d[A-Z0-9-]{{2,}})", re.IGNORECASE
    )
    return any(m.group(1) != val for src in (observed_text, compact_obs) for m in pat.finditer(src))


def _has_corrupted_field_candidate(
    field: dict,
    val: str,
    observed_text: str,
    compact_obs: str,
) -> bool:
    fname = str(field.get("field", "")).lower()
    fkind = str(field.get("kind", "")).lower()

    if fkind == "money" or fname in {"total_amount", "declared_value", "settlement_sum"}:
        return _has_corrupted_money(fname, val, observed_text, compact_obs)
    if fkind == "iso_date" or fname in {"date_iso", "issue_date"}:
        return _has_corrupted_iso_date(val, observed_text, compact_obs)
    if fkind == "iban" or fname == "iban":
        return _has_corrupted_iban(val, observed_text, compact_obs)
    if fkind == "mrz" or fname in {"mrz_line1", "mrz_line2"}:
        return _has_corrupted_mrz(fname, val, compact_obs)
    if fname in {"ean13", "itf14", "gtin"}:
        return _has_corrupted_gtin(fname, val, compact_obs)
    return _has_corrupted_identifier(fname, val, observed_text, compact_obs)


def audit_critical_fields(
    critical_fields: Sequence[dict],
    observed_text: str,
) -> dict[str, float | int]:
    """Verifies exact critical field occurrences with zero character coercion."""
    expected = len(critical_fields)
    if expected == 0:
        return {
            "expected_count": 0,
            "verified_count": 0,
            "matched_count": 0,
            "abstained_count": 0,
            "hallucinated_count": 0,
            "precision_pct": 100.0,
        }
    compact_obs = re.sub(r"\s+", " ", observed_text)
    matched = 0
    abstained = 0
    hallucinated = 0
    for field in critical_fields:
        val = str(field.get("value", "")).strip()
        if not val:
            continue
        fkind = str(field.get("kind", "")).lower()
        if _contains_exact_field_value(observed_text, compact_obs, val, fkind):
            matched += 1
        elif _has_corrupted_field_candidate(field, val, observed_text, compact_obs):
            hallucinated += 1
        else:
            abstained += 1
    denom = matched + hallucinated
    precision = (100.0 * matched / denom) if denom > 0 else 100.0
    return {
        "expected_count": expected,
        "verified_count": matched,
        "matched_count": matched,
        "abstained_count": abstained,
        "hallucinated_count": hallucinated,
        "precision_pct": precision,
    }


def _measure_patch_slice_ys(patch: np.ndarray, y0: int) -> list[float]:
    width = int(patch.shape[1])
    n_slices = 10
    slice_w = max(8, width // n_slices)
    ys: list[float] = []
    for s_idx in range(n_slices):
        sx0 = s_idx * slice_w
        sx1 = min(width, (s_idx + 1) * slice_w)
        if sx1 <= sx0:
            continue
        p = patch[:, sx0:sx1].sum(axis=1)
        pmax = float(p.max())
        if pmax < 300.0:
            continue
        above = np.where(p >= 0.45 * pmax)[0]
        if len(above) == 0:
            continue
        b = int(above[-1])
        if b + 1 < len(p):
            frac = (p[b] - 0.45 * pmax) / max(1e-6, float(p[b] - p[b + 1]))
            ys.append(y0 + b + float(np.clip(frac, 0.0, 1.0)))
        else:
            ys.append(float(y0 + b))
    return ys


def measure_baseline_rms_px(
    image_or_path: Path | Image.Image,
    baseline_anchors: Sequence[dict] | None,
    width_mm: float,
    height_mm: float,
) -> float | None:
    """Measures RMS deviation (px @ 300 DPI) of horizontal text baselines from straight lines."""
    img = Image.open(image_or_path) if isinstance(image_or_path, Path) else image_or_path
    gray = np.asarray(img.convert("L"), dtype=np.float32)
    h, w = gray.shape
    scale_x = w / max(1e-6, width_mm)
    scale_y = h / max(1e-6, height_mm)

    anchors = list(baseline_anchors or [])
    if not anchors:
        anchors = [
            {"y_mm": height_mm * frac, "x0_mm": width_mm * 0.12, "x1_mm": width_mm * 0.88}
            for frac in (0.22, 0.35, 0.50, 0.65, 0.78)
        ]

    sq_errors: list[float] = []
    search_half_px = max(14, round(0.010 * h))
    band_half_px = max(10, round(0.0055 * h))
    for anchor in anchors:
        yc_guess = round(float(anchor["y_mm"]) * scale_y)
        x0 = max(0, round(float(anchor.get("x0_mm", width_mm * 0.1)) * scale_x))
        x1 = min(w, round(float(anchor.get("x1_mm", width_mm * 0.9)) * scale_x))
        if x1 - x0 < 32:
            continue
        wy0 = max(0, yc_guess - search_half_px)
        wy1 = min(h, yc_guess + search_half_px + 1)
        full_proj = np.clip(180.0 - gray[wy0:wy1, x0:x1], 0.0, 180.0).sum(axis=1)
        if float(full_proj.max()) <= 0.0:
            continue
        yc = wy0 + int(np.argmax(full_proj))
        y0 = max(0, yc - band_half_px)
        y1 = min(h, yc + band_half_px + 1)
        patch = np.clip(180.0 - gray[y0:y1, x0:x1], 0.0, 180.0)
        ys = _measure_patch_slice_ys(patch, y0)
        if len(ys) >= 4:
            mean_y = sum(ys) / len(ys)
            sq_errors.extend((y_val - mean_y) ** 2 for y_val in ys)

    if not sq_errors:
        return None
    dpi_factor = (height_mm / 25.4 * 300.0) / max(1.0, float(h))
    return float(math.sqrt(sum(sq_errors) / len(sq_errors)) * dpi_factor)


def _fit_slanted_edge_line(roi: np.ndarray) -> tuple[float, float] | None:
    rh, rw = roi.shape
    xs = np.arange(rw - 1, dtype=np.float64) + 0.5
    row_x: list[float] = []
    row_y: list[float] = []
    for r in range(rh):
        grad = np.abs(np.diff(roi[r]))
        gmax = float(grad.max())
        if gmax < 15.0:
            continue
        weights = np.where(grad >= 0.2 * gmax, grad, 0.0)
        wsum = float(weights.sum())
        if wsum > 0.0:
            row_x.append(float((weights * xs).sum() / wsum))
            row_y.append(float(r))
    if len(row_y) < 8:
        return None
    slope, intercept = np.polyfit(np.asarray(row_y), np.asarray(row_x), 1)
    return float(slope), float(intercept)


def _compute_oversampled_lsf(
    roi: np.ndarray,
    slope: float,
    intercept: float,
    oversample: int = 4,
) -> np.ndarray | None:
    rh, rw = roi.shape
    yy, xx = np.mgrid[0:rh, 0:rw]
    dist = xx - (slope * yy + intercept)
    half_span = min(12.0, rw * 0.4)
    mask = (dist >= -half_span) & (dist <= half_span)
    d_vals = dist[mask]
    p_vals = roi[mask]
    n_bins = round(2.0 * half_span * oversample)
    if n_bins < 32:
        return None

    bin_idx = np.clip(((d_vals + half_span) * oversample).astype(np.int64), 0, n_bins - 1)
    sums = np.bincount(bin_idx, weights=p_vals, minlength=n_bins)
    counts = np.bincount(bin_idx, minlength=n_bins)
    valid = counts > 0
    if not np.all(valid):
        idx_all = np.arange(n_bins)
        esf = np.interp(idx_all, idx_all[valid], sums[valid] / counts[valid])
    else:
        esf = sums / counts

    lsf = np.abs(np.gradient(esf))
    if float(lsf.sum()) <= 1e-9:
        return None
    peak = int(np.argmax(lsf))
    hw_rad = min(peak, n_bins - 1 - peak, n_bins // 2)
    if hw_rad >= 4:
        win = np.zeros_like(lsf)
        win[peak - hw_rad : peak + hw_rad + 1] = np.hamming(2 * hw_rad + 1)
        lsf = lsf * win
    return lsf


def _mtf50_from_lsf(lsf: np.ndarray, oversample: int = 4) -> float:
    n_bins = len(lsf)
    n_fft = max(512, 1 << math.ceil(math.log2(n_bins * 4)))
    mtf = np.abs(np.fft.rfft(lsf, n=n_fft))
    if mtf[0] <= 1e-12:
        return 0.0
    mtf /= mtf[0]

    freqs = np.fft.rfftfreq(n_fft, d=1.0 / oversample)
    nyq_mask = freqs <= 0.65
    freqs = freqs[nyq_mask]
    mtf = mtf[nyq_mask]

    for i in range(1, len(mtf)):
        if mtf[i] <= 0.5:
            m0, m1 = float(mtf[i - 1]), float(mtf[i])
            f0, f1 = float(freqs[i - 1]), float(freqs[i])
            if abs(m0 - m1) < 1e-12:
                return f1
            t = (m0 - 0.5) / (m0 - m1)
            return f0 + t * (f1 - f0)
    return float(freqs[-1])


def measure_slanted_edge_mtf50(
    image_or_path: Path | Image.Image,
    roi_norm: Sequence[float] | None = None,
) -> float:
    """Computes ISO 12233 slanted-edge MTF50 in cycles/pixel from an edge ROI [x0, y0, x1, y1]."""
    img = Image.open(image_or_path) if isinstance(image_or_path, Path) else image_or_path
    gray = np.asarray(img.convert("L"), dtype=np.float64)
    h, w = gray.shape
    if roi_norm is not None:
        x0 = max(0, round(roi_norm[0] * w))
        y0 = max(0, round(roi_norm[1] * h))
        x1 = min(w, round(roi_norm[2] * w))
        y1 = min(h, round(roi_norm[3] * h))
    else:
        x0, y0, x1, y1 = 0, 0, w, h

    roi = gray[y0:y1, x0:x1]
    rh, rw = roi.shape
    if rh < 16 or rw < 16:
        return 0.0

    gx = np.abs(np.diff(roi, axis=1)).mean()
    gy = np.abs(np.diff(roi, axis=0)).mean()
    if gy > gx:
        roi = roi.T

    edge_line = _fit_slanted_edge_line(roi)
    if edge_line is None:
        return 0.0
    lsf = _compute_oversampled_lsf(roi, edge_line[0], edge_line[1], oversample=4)
    if lsf is None:
        return 0.0
    return _mtf50_from_lsf(lsf, oversample=4)


def list_png_chunks(png_bytes: bytes) -> list[bytes]:
    """Returns ordered 4-byte chunk types present in a PNG stream."""
    if not png_bytes.startswith(PNG_SIGNATURE):
        raise ValueError("Invalid PNG signature")
    chunks: list[bytes] = []
    pos = len(PNG_SIGNATURE)
    while pos + 8 <= len(png_bytes):
        length = int.from_bytes(png_bytes[pos : pos + 4], "big")
        ctype = png_bytes[pos + 4 : pos + 8]
        chunk_end = pos + 12 + length
        if chunk_end > len(png_bytes):
            raise ValueError("Truncated PNG chunk")
        chunks.append(ctype)
        pos = chunk_end
    return chunks


def strip_png_text_and_ancillary_chunks(png_path: Path) -> bytes:
    """Rebuilds PNG stream keeping strictly critical image chunks (IHDR/PLTE/tRNS/IDAT/IEND)."""
    data = png_path.read_bytes()
    if not data.startswith(PNG_SIGNATURE):
        raise ValueError(f"Invalid PNG signature in {png_path}")
    out = bytearray(PNG_SIGNATURE)
    pos = len(PNG_SIGNATURE)
    while pos + 8 <= len(data):
        length = int.from_bytes(data[pos : pos + 4], "big")
        ctype = data[pos + 4 : pos + 8]
        chunk_end = pos + 12 + length
        if chunk_end > len(data):
            raise ValueError(f"Truncated PNG chunk in {png_path}")
        if ctype in CRITICAL_PNG_CHUNKS:
            out.extend(data[pos:chunk_end])
        pos = chunk_end
    cleaned = bytes(out)
    remaining = set(list_png_chunks(cleaned))
    leaked = remaining & FORBIDDEN_TEXT_CHUNKS
    if leaked:
        raise AssertionError(f"Metadata chunks survived stripping: {leaked}")
    return cleaned
