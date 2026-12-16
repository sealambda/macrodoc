#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Clean-room pure-Python SVG barcode & check-digit facade for C1-C8 torture sheets."""

from __future__ import annotations

from macrodoc_dev.bench.barcode_1d import (
    encode_code128_svg,
    encode_ean13_svg,
    encode_itf14_svg,
    gs1_mod10_check_digit,
    make_ean13,
    make_itf14,
)
from macrodoc_dev.bench.barcode_2d import encode_datamatrix_svg, encode_pdf417_svg, encode_qr_svg

__all__ = [
    "encode_barcode_svg",
    "encode_code128_svg",
    "encode_datamatrix_svg",
    "encode_ean13_svg",
    "encode_itf14_svg",
    "encode_pdf417_svg",
    "encode_qr_svg",
    "gs1_mod10_check_digit",
    "icao9303_check_digit",
    "make_ean13",
    "make_iban",
    "make_icao_td3_mrz",
    "make_itf14",
]


# ---------------------------------------------------------------------------
# Standard document identifier check-digit helpers (IBAN Mod-97, ICAO 9303)
# ---------------------------------------------------------------------------


def make_iban(country: str, bank_account: str) -> str:
    """Generates a valid ISO 13616 IBAN with Mod-97-10 check digits."""
    country = country.upper()
    bban = bank_account.upper()
    if len(country) != 2 or not country.isalpha() or not bban.isalnum():
        raise ValueError("Invalid IBAN country or BBAN")

    def _expand(s: str) -> str:
        out = []
        for ch in s:
            if ch.isdigit():
                out.append(ch)
            else:
                out.append(str(ord(ch) - ord("A") + 10))
        return "".join(out)

    numeric = int(_expand(bban + country + "00"))
    check = 98 - (numeric % 97)
    return f"{country}{check:02d}{bban}"


def icao9303_check_digit(field: str) -> str:
    """Computes ICAO 9303 MRZ check digit using 7-3-1 weights."""
    weights = (7, 3, 1)
    total = 0
    for idx, ch in enumerate(field):
        if ch == "<":
            val = 0
        elif "0" <= ch <= "9":
            val = ord(ch) - ord("0")
        elif "A" <= ch <= "Z":
            val = ord(ch) - ord("A") + 10
        else:
            raise ValueError(f"Invalid ICAO 9303 MRZ character {ch!r}")
        total += val * weights[idx % 3]
    return str(total % 10)


def make_icao_td3_mrz(
    doc_num: str,
    nationality: str,
    birth_yymmdd: str,
    sex: str,
    expiry_yymmdd: str,
    surname: str,
    given_names: str,
) -> tuple[str, str]:
    """Constructs a valid 2x44-char ICAO 9303 TD3 passport MRZ."""
    issuing_state = nationality[:3].upper()
    name_part = f"{surname.upper()}<<{given_names.upper().replace(' ', '<')}"
    name_part = name_part[:39].ljust(39, "<")
    line1 = f"P<{issuing_state:<3}{name_part}"[:44]

    doc_padded = doc_num.upper()[:9].ljust(9, "<")
    doc_cd = icao9303_check_digit(doc_padded)
    dob_cd = icao9303_check_digit(birth_yymmdd)
    exp_cd = icao9303_check_digit(expiry_yymmdd)
    personal = "<<<<<<<<<<<<<<"
    personal_cd = icao9303_check_digit(personal)
    composite = (
        doc_padded
        + doc_cd
        + birth_yymmdd
        + dob_cd
        + expiry_yymmdd
        + exp_cd
        + personal
        + personal_cd
    )
    comp_cd = icao9303_check_digit(composite)
    line2 = (
        f"{doc_padded}{doc_cd}{issuing_state:<3}"
        f"{birth_yymmdd}{dob_cd}{sex[:1].upper()}{expiry_yymmdd}{exp_cd}"
        f"{personal}{personal_cd}{comp_cd}"
    )
    if len(line1) != 44 or len(line2) != 44:
        raise ValueError(f"Expected 44-char ICAO TD3 MRZ lines, got {len(line1)} and {len(line2)}")
    return line1, line2


def encode_barcode_svg(symbology: str, payload: str, with_caption: bool = False) -> str:
    """Unified dispatcher for C1-C8 barcode SVG generation."""
    norm = symbology.upper()
    if norm == "EAN_13":
        return encode_ean13_svg(payload, with_caption=with_caption)
    if norm == "CODE_128":
        return encode_code128_svg(payload, with_caption=with_caption)
    if norm in ("ITF", "ITF_14", "ITF-14"):
        return encode_itf14_svg(payload, with_caption=with_caption)
    if norm == "QR_CODE":
        return encode_qr_svg(payload)
    if norm == "DATA_MATRIX":
        return encode_datamatrix_svg(payload)
    if norm == "PDF_417":
        return encode_pdf417_svg(payload)
    raise ValueError(f"Unsupported barcode symbology: {symbology!r}")
