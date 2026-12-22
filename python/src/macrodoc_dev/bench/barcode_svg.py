#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""SVG barcodes and check-digit helpers (GS1, IBAN, ICAO 9303) for C1-C8 torture sheets."""

from __future__ import annotations

import zxingcpp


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


def encode_barcode_svg(symbology: str, payload: str) -> str:
    """Encodes payload as an SVG barcode, quiet zone included."""
    barcode_format = zxingcpp.barcode_format_from_str(symbology)
    return zxingcpp.create_barcode(payload, barcode_format).to_svg()
