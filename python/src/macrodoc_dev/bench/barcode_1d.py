# SPDX-License-Identifier: MPL-2.0
"""Clean-room 1D linear barcode SVG encoders (EAN-13, Code 128 Set B, ITF-14) and GS1 helpers."""

from __future__ import annotations

from collections.abc import Sequence


def gs1_mod10_check_digit(digits_without_check: str) -> str:
    """Computes GS1 Mod-10 check digit for EAN-13 (12 digits) or ITF-14 (13 digits)."""
    if not digits_without_check or not digits_without_check.isdigit():
        raise ValueError(f"Expected numeric payload, got {digits_without_check!r}")
    total = 0
    for idx, ch in enumerate(reversed(digits_without_check)):
        weight = 3 if idx % 2 == 0 else 1
        total += int(ch) * weight
    return str((10 - (total % 10)) % 10)


def make_ean13(prefix12: str) -> str:
    if len(prefix12) != 12 or not prefix12.isdigit():
        raise ValueError("EAN-13 requires 12 numeric payload digits")
    return prefix12 + gs1_mod10_check_digit(prefix12)


def make_itf14(prefix13: str) -> str:
    if len(prefix13) != 13 or not prefix13.isdigit():
        raise ValueError("ITF-14 requires 13 numeric payload digits")
    return prefix13 + gs1_mod10_check_digit(prefix13)


def bars_to_svg(
    rows_runs: Sequence[Sequence[tuple[bool, int]]],
    module_px: float = 4.0,
    row_height_px: float = 120.0,
    quiet_modules: int = 12,
    caption: str | None = None,
) -> str:
    """Renders 1D or stacked-row bar runs into a crisp black-on-white SVG."""
    total_modules = sum(w for _, w in rows_runs[0])
    width = (total_modules + 2 * quiet_modules) * module_px
    caption_h = 22.0 if caption else 0.0
    height = len(rows_runs) * row_height_px + 2 * quiet_modules * (module_px * 0.5) + caption_h
    y_pad = quiet_modules * (module_px * 0.5)

    rects: list[str] = [f'<rect width="{width:.2f}" height="{height:.2f}" fill="#FFFFFF"/>']
    for r_idx, runs in enumerate(rows_runs):
        x = quiet_modules * module_px
        y = y_pad + r_idx * row_height_px
        for is_bar, mod_w in runs:
            w_px = mod_w * module_px
            if is_bar:
                rects.append(
                    f'<rect x="{x:.2f}" y="{y:.2f}" width="{w_px:.2f}" height="{row_height_px:.2f}" fill="#000000"/>'
                )
            x += w_px
    if caption:
        text_y = height - 5.0
        rects.append(
            f'<text x="{width / 2:.2f}" y="{text_y:.2f}" text-anchor="middle" '
            f'font-family="DejaVu Sans Mono, monospace" font-size="14" fill="#000000">{caption}</text>'
        )
    body = "\n  ".join(rects)
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width:.2f}" height="{height:.2f}" '
        f'viewBox="0 0 {width:.2f} {height:.2f}">\n  {body}\n</svg>\n'
    )


# ---------------------------------------------------------------------------
# EAN-13 (ISO/IEC 15420)
# ---------------------------------------------------------------------------

_EAN_L = (
    "0001101",
    "0011001",
    "0010011",
    "0111101",
    "0100011",
    "0110001",
    "0101111",
    "0111011",
    "0110111",
    "0001011",
)
_EAN_G = (
    "0100111",
    "0110011",
    "0011011",
    "0100001",
    "0011101",
    "0111001",
    "0000101",
    "0010001",
    "0001001",
    "0010111",
)
_EAN_R = (
    "1110010",
    "1100110",
    "1101100",
    "1000010",
    "1011100",
    "1001110",
    "1010000",
    "1000100",
    "1001000",
    "1110100",
)
_EAN_PARITY = (
    "LLLLLL",
    "LLGLGG",
    "LLGGLG",
    "LLGGGL",
    "LGLLGG",
    "LGGLLG",
    "LGGGLL",
    "LGLGLG",
    "LGLGGL",
    "LGGLGL",
)


def encode_ean13_svg(code13: str, with_caption: bool = True) -> str:
    if len(code13) == 12:
        code13 = make_ean13(code13)
    if len(code13) != 13 or not code13.isdigit():
        raise ValueError(f"Invalid EAN-13 payload: {code13!r}")
    if gs1_mod10_check_digit(code13[:12]) != code13[12]:
        raise ValueError(f"EAN-13 check digit mismatch for {code13!r}")

    bits = ["101"]
    parity = _EAN_PARITY[int(code13[0])]
    for i in range(6):
        d = int(code13[1 + i])
        bits.append(_EAN_L[d] if parity[i] == "L" else _EAN_G[d])
    bits.append("01010")
    bits.extend(_EAN_R[int(code13[7 + i])] for i in range(6))
    bits.append("101")
    bitstr = "".join(bits)

    runs: list[tuple[bool, int]] = []
    cur = bitstr[0]
    cnt = 0
    for b in bitstr:
        if b == cur:
            cnt += 1
        else:
            runs.append((cur == "1", cnt))
            cur = b
            cnt = 1
    runs.append((cur == "1", cnt))
    return bars_to_svg(
        [runs],
        module_px=4.0,
        row_height_px=110.0,
        quiet_modules=12,
        caption=code13 if with_caption else None,
    )


# ---------------------------------------------------------------------------
# Code 128 Set B (ISO/IEC 15417)
# ---------------------------------------------------------------------------

_CODE128_PATTERNS: tuple[str, ...] = (
    "212222",
    "222122",
    "222221",
    "121223",
    "121322",
    "131222",
    "122213",
    "122312",
    "132212",
    "221213",
    "221312",
    "231212",
    "112232",
    "122132",
    "122231",
    "113222",
    "123122",
    "123221",
    "223211",
    "221132",
    "221231",
    "213212",
    "223112",
    "312131",
    "311222",
    "321122",
    "321221",
    "312212",
    "322112",
    "322211",
    "212123",
    "212321",
    "232121",
    "111323",
    "131123",
    "131321",
    "112313",
    "132113",
    "132311",
    "211313",
    "231113",
    "231311",
    "112133",
    "112331",
    "132131",
    "113123",
    "113321",
    "133121",
    "313121",
    "211331",
    "231131",
    "213113",
    "213311",
    "213131",
    "311123",
    "311321",
    "331121",
    "312113",
    "312311",
    "332111",
    "314111",
    "221411",
    "431111",
    "111224",
    "111422",
    "121124",
    "121421",
    "141122",
    "141221",
    "112214",
    "112412",
    "122114",
    "122411",
    "142112",
    "142211",
    "241211",
    "221114",
    "413111",
    "241112",
    "134111",
    "111242",
    "121142",
    "121241",
    "114212",
    "124112",
    "124211",
    "411212",
    "421112",
    "421211",
    "212141",
    "214121",
    "412121",
    "111143",
    "111341",
    "131141",
    "114113",
    "114311",
    "411113",
    "411311",
    "113141",
    "114131",
    "311141",
    "411131",
    "211412",
    "211214",
    "211232",
    "2331112",
)


def encode_code128_svg(payload: str, with_caption: bool = True) -> str:
    if not payload or any(ord(ch) < 32 or ord(ch) > 126 for ch in payload):
        raise ValueError(f"Code 128 Set B requires printable ASCII, got {payload!r}")
    values = [104] + [ord(ch) - 32 for ch in payload]
    checksum = values[0]
    for pos, val in enumerate(values[1:], start=1):
        checksum += pos * val
    values.append(checksum % 103)
    values.append(106)

    runs: list[tuple[bool, int]] = []
    for sym in values:
        pat = _CODE128_PATTERNS[sym]
        for idx, digit in enumerate(pat):
            runs.append((idx % 2 == 0, int(digit)))
    return bars_to_svg(
        [runs],
        module_px=3.2,
        row_height_px=105.0,
        quiet_modules=12,
        caption=payload if with_caption else None,
    )


# ---------------------------------------------------------------------------
# ITF-14 / Interleaved 2 of 5 (ISO/IEC 16390)
# ---------------------------------------------------------------------------

_ITF_WEIGHTS = (
    "nnwwn",
    "wnnnw",
    "nwnnw",
    "wwnnn",
    "nnwnw",
    "wnwnn",
    "nwwnn",
    "nnnww",
    "wnnwn",
    "nwnwn",
)


def encode_itf14_svg(code14: str, with_caption: bool = True) -> str:
    if len(code14) == 13:
        code14 = make_itf14(code14)
    if len(code14) != 14 or not code14.isdigit():
        raise ValueError(f"ITF-14 requires 14 digits, got {code14!r}")
    if gs1_mod10_check_digit(code14[:13]) != code14[13]:
        raise ValueError(f"ITF-14 check digit mismatch for {code14!r}")

    runs: list[tuple[bool, int]] = [(True, 1), (False, 1), (True, 1), (False, 1)]
    for idx in range(0, len(code14), 2):
        bar_pat = _ITF_WEIGHTS[int(code14[idx])]
        spc_pat = _ITF_WEIGHTS[int(code14[idx + 1])]
        for b_ch, s_ch in zip(bar_pat, spc_pat, strict=True):
            runs.append((True, 3 if b_ch == "w" else 1))
            runs.append((False, 3 if s_ch == "w" else 1))
    runs.extend([(True, 3), (False, 1), (True, 1)])
    return bars_to_svg(
        [runs],
        module_px=3.6,
        row_height_px=300.0,
        quiet_modules=14,
        caption=code14 if with_caption else None,
    )
