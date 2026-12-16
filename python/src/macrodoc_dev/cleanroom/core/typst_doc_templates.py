# SPDX-License-Identifier: MPL-2.0
"""Clean-room CC0-1.0 procedural Typst document templates for MacroDoc-Synth3D-CC0.

Provides vocabulary pools, Typst visual primitives (header, 1D/2D barcode blocks,
ICAO MRZ check digits), and the 8 synthetic document template builders used by
`generate_typst_corpus.py`.
"""

from __future__ import annotations

import random

TEMPLATE_NAMES = (
    "invoice_receipt",
    "dense_legal_tax",
    "financial_statement",
    "book_spread",
    "barcode_sheet",
    "specimen_id_mrz",
    "annotated_sheet",
    "multilingual_prose",
)

# Clean-room CC0-1.0 procedural vocabulary pools (no external corpus text)
_PAPER_TINTS = ("#ffffff", "#ffffff", "#fcfbf8", "#faf6ee", "#f6f7fa", "#f4f2ea", "#f9f9f6")
_INK_TONES = ("#111111", "#1a1a1a", "#262a30", "#1c2d42", "#3a3d42", "#555960")
_LIGHT_INK_TONES = ("#6b7078", "#787d85", "#838890", "#5d6878")
_ACCENT_HEX = ("#1d4ed8", "#0f766e", "#991b1b", "#4338ca", "#374151", "#854d0e")
_SERIF_FONTS = ("Libertinus Serif", "New Computer Modern")
ALL_LATIN_FONTS = ("Libertinus Serif", "New Computer Modern", "DejaVu Sans Mono")

VENDORS = (
    ("NORTHWIND ARCHIVAL MART", "140 Harbor Ave, Portland, OR"),
    ("MERIDIAN PRECISION OPTICS", "420 Meridian Way, Suite 300, Austin, TX"),
    ("CEDARGROVE PAPER & BINDERY", "88 Millpond Rd, Burlington, VT"),
    ("SOLSTICE LAB SUPPLIES GMBH", "Lindenstrasse 19, 80331 Munich"),
    ("VERDANT FREIGHT LOGISTICS", "712 Dockside Pkwy, Rotterdam"),
    ("ALDER CREEK HARDWARE CO.", "29 Timberline Dr, Spokane, WA"),
    ("HELIOS METROLOGY SYSTEMS", "15 Rue Pasteur, 69007 Lyon"),
    ("CASCADE MUNICIPAL UTILITY", "500 Civic Plaza, Tacoma, WA"),
    ("BOREALIS COLD-CHAIN FOODS", "93 Market St, Halifax, NS"),
    ("STRATA DIAGNOSTIC IMAGING", "310 Oakridge Blvd, Madison, WI"),
)

ITEM_NOUNS = (
    "Archival Bond Ream 500ct",
    "Thermal Roll 80mm Coreless",
    "Calibrated Color Target Card",
    "Acid-Free Folio Folder Pack",
    "Fiber Optical Patch Cable 2m",
    "Micrometer Stage Alignment Pin",
    "Polyester Protective Sleeve",
    "Matte Pigment Ink Cartridge",
    "Barcoded Asset Label Spool",
    "Stainless Bench Caliper 150mm",
    "Anti-Static Document Tray",
    "Linen Bookbinding Thread",
    "Carbonless Ledger Pad 100sh",
    "Glass Platen Cleaning Kit",
    "LED Diffuser Strip 5000K",
    "Cotton Rag Proofing Sheet",
    "Precision Steel Rule 30cm",
    "Desiccant Storage Canister",
    "Nitrile Handling Gloves Box",
    "Silicone Roller Maintenance Kit",
)

CURRENCIES = ("USD", "EUR", "GBP", "CHF", "CAD")

_PROSE_SUBJECTS = (
    "An uncoated cellulose sheet",
    "A folded archival ledger",
    "Every rectilinear calibration target",
    "An isometric paper panel",
    "The optical imaging plane",
    "A multi-column statutory schedule",
    "A stitched signature in a bound volume",
    "Each calibrated camera projection",
    "A matte pigment glyph stroke",
    "The physical gutter hinge",
    "A low-contrast carbon copy form",
    "The measured lens focal plane",
    "A high-density thermal receipt strip",
    "Every verified barcode quiet zone",
    "An oblique desktop capture",
    "The diffuse lighting envelope",
)

_PROSE_VERBS = (
    "maintains local metric continuity across",
    "exhibits piecewise-smooth surface normals along",
    "preserves thin punctuation ascenders under",
    "separates specular surface glare from",
    "stabilizes projective corner correspondence during",
    "anchors numeric column alignment throughout",
    "constrains residual displacement gradients across",
    "records unambiguous line-item checksums within",
    "bounds Jacobian area distortion near",
    "isolates background counter texture beneath",
    "retains uniform stroke width across",
    "prevents geometric foldover artifacts along",
)

_PROSE_OBJECTS = (
    "sharp crease boundaries without synthetic texture hallucination",
    "oblique viewing angles approaching thirty-five degrees of camera tilt",
    "uncoated ivory stock illuminated by mixed tungsten and daylight sources",
    "tight page margins where handheld thumb shadows enter the outer border",
    "compact multi-column tables containing dense decimal monetary entries",
    "deep central spine curvature typical of thick hardcover reference volumes",
    "low-contrast pencil annotations drafted alongside printed tabular rules",
    "narrow coiled thermal paper strips subject to longitudinal cylindrical curl",
    "high-frequency one-dimensional guard bars and two-dimensional finder patterns",
    "dual-sided duplex pages exhibiting subtle reverse-face ink show-through",
    "glossy laminated specimen cards reflecting overhead ceiling luminaires",
    "archival multi-script records combining Latin, Greek, Cyrillic, and CJK text",
)

_PROSE_FOLLOWUPS = (
    "Field measurements confirm residual drift below {val1:.2f} mm across {n1} sampled grid intervals.",
    "During verification run #{code}, mean contrast remained at {val1:.1f}% across all {n1} inspection zones.",
    "Table {sec}.{sub} summarizes tolerances between {val1:.2f} and {val2:.2f} units at {n1} DPI nominal scale.",
    "Operators recorded {n1} independent trials on {date} with maximum deviation {val1:.3f} normalized units.",
    "Under policy ref MD-{code}, every numeric digest requires deterministic audit reproducibility.",
    "Secondary checks at station {sub} verified {n1} boundary samples with zero inverted cell orientations.",
    "When ambient illuminance shifted from {n1}0 lx to {n2}0 lx, background reflectance stayed smoothly harmonic.",
    "Subsequent review note {sec}-{sub} documented legible hairlines at {val1:.1f} pt nominal glyph height.",
)

CHAPTER_TITLES = (
    "Geometric Metrology",
    "Archival Optics and Photometry",
    "Developable Paper Mechanics",
    "Projective Mapping Foundations",
    "Lossless Document Compression",
    "Tabular Ledger Conventions",
    "Physical Typography and Ink",
    "Deterministic Field Verification",
    "Surface Reflectance Models",
    "Multi-Script Typesetting Notes",
)

_LEGAL_TOPICS = (
    "Statutory Retention & Reconciliation",
    "Cross-Border Customs Valuation",
    "Municipal Assessment & Exemption",
    "Commercial Lease Indemnity",
    "Equipment Calibration Compliance",
    "Auditable Ledger Disclosure",
    "Escrow Disbursement Schedule",
    "Quarterly Withholding Certification",
)

ACCOUNT_NAMES = (
    "Core Infrastructure Operations",
    "Optical Calibration Services",
    "Archival Storage & Media",
    "Field Logistics & Transit",
    "Quality Assurance Audits",
    "Facility Utilities & Power",
    "Precision Tooling Amortization",
    "Regulatory Filing Fees",
    "Contract Engineering Support",
    "Materials & Paper Inventory",
    "Equipment Preventive Service",
    "Regional Distribution Freight",
    "Laboratory Consumables",
    "Data Integrity Verification",
    "Insurance & Risk Reserve",
    "Capital Maintenance Allocation",
)


def unique_paragraph(rng: random.Random, doc_idx: int, para_idx: int, sentences: int = 3) -> str:
    """Generate a unique CC0-1.0 paragraph with zero sentence duplication on the same page."""
    subjs = rng.sample(_PROSE_SUBJECTS, k=min(sentences, len(_PROSE_SUBJECTS)))
    verbs = rng.sample(_PROSE_VERBS, k=min(sentences, len(_PROSE_VERBS)))
    objs = rng.sample(_PROSE_OBJECTS, k=min(sentences, len(_PROSE_OBJECTS)))
    parts = [f"{subjs[s_i]} {verbs[s_i]} {objs[s_i]}." for s_i in range(sentences)]
    f_tmpl = _PROSE_FOLLOWUPS[
        (doc_idx * 7 + para_idx * 3 + rng.randint(0, 99)) % len(_PROSE_FOLLOWUPS)
    ]
    val1 = rng.uniform(0.12, 9.85)
    val2 = val1 + rng.uniform(0.25, 4.50)
    date_s = f"2026-{rng.randint(1, 12):02d}-{rng.randint(1, 28):02d}"
    parts.append(
        f_tmpl.format(
            val1=val1,
            val2=val2,
            n1=rng.randint(12, 64),
            n2=rng.randint(65, 140),
            code=f"{(doc_idx * 31 + para_idx * 17) % 9000 + 1000}",
            sec=rng.randint(1, 14),
            sub=rng.randint(1, 9),
            date=date_s,
        )
    )
    return " ".join(parts)


def icao_check_digit(field: str) -> str:
    weights = (7, 3, 1)
    total = 0
    for i, ch in enumerate(field):
        if "0" <= ch <= "9":
            v = ord(ch) - ord("0")
        elif "A" <= ch <= "Z":
            v = ord(ch) - ord("A") + 10
        else:
            v = 0
        total += v * weights[i % 3]
    return str(total % 10)


def typst_header(
    fill_hex: str = "#ffffff",
    font: str = "Libertinus Serif",
    size_pt: float = 9.5,
    *,
    ink_hex: str = "#111111",
    margin_spec: str = "28pt",
    width: str = "512pt",
    height: str = "724pt",
) -> str:
    return (
        f'#set page(width: {width}, height: {height}, margin: {margin_spec}, fill: rgb("{fill_hex}"))\n'
        f'#set text(font: "{font}", size: {size_pt:.1f}pt, fill: rgb("{ink_hex}"))\n'
    )


def bars_typst(seed_val: int, count: int, h_pt: float, ink_hex: str = "#000000") -> str:
    r = random.Random(seed_val)  # noqa: S311  # deterministic non-crypto barcode visual RNG
    rects = []
    for idx_b in range(count):
        w = 1.2 if (idx_b < 3 or idx_b >= count - 3) else r.choice([1.0, 1.8, 2.6, 3.2])
        fill = ink_hex if idx_b % 2 == 0 else "#ffffff"
        rects.append(
            f'rect(width: {w:.1f}pt, height: {h_pt:.1f}pt, fill: rgb("{fill}"), stroke: none)'
        )
    return f'#box(fill: white, inset: 7pt, stroke: 0.4pt + rgb("#cccccc"))[#stack(dir: ltr, spacing: 0pt, {", ".join(rects)})]'


def qr_matrix_typst(
    seed_val: int, size_n: int = 21, mod_pt: float = 3.2, ink_hex: str = "#000000"
) -> str:
    r = random.Random(seed_val)  # noqa: S311  # deterministic non-crypto QR visual RNG
    cells = []
    for y in range(size_n):
        for x in range(size_n):
            in_tl = x < 7 and y < 7
            in_tr = x >= size_n - 7 and y < 7
            in_bl = x < 7 and y >= size_n - 7
            if in_tl or in_tr or in_bl:
                lx = x if x < 7 else x - (size_n - 7)
                ly = y if y < 7 else y - (size_n - 7)
                black = (lx in (0, 6) or ly in (0, 6)) or (2 <= lx <= 4 and 2 <= ly <= 4)
            elif x == 6 or y == 6:
                black = ((x + y) % 2) == 0
            else:
                black = r.random() > 0.48
            color_hex = ink_hex if black else "#ffffff"
            cells.append(
                f'rect(width: {mod_pt}pt, height: {mod_pt}pt, fill: rgb("{color_hex}"), stroke: none)'
            )
    return (
        f'#box(fill: white, inset: 7pt, stroke: 0.4pt + rgb("#cccccc"))['
        f"#grid(columns: ({', '.join([f'{mod_pt}pt'] * size_n)}), gutter: 0pt, {', '.join(cells)})]"
    )


def build_invoice_receipt(doc_idx: int, rng: random.Random) -> tuple[str, dict]:
    variant = rng.choice(
        ("thermal_narrow", "thermal_wide", "commercial_banner", "minimal_hairline", "utility_bill")
    )
    is_thermal = variant.startswith("thermal")
    faded = rng.random() < (0.45 if is_thermal else 0.15)
    vendor, addr = rng.choice(VENDORS)
    currency = rng.choice(CURRENCIES)
    tax_rate = rng.choice((0.05, 0.075, 0.0825, 0.10, 0.19, 0.21))
    n_items = rng.randint(4, 11)
    chosen_items = rng.choices(ITEM_NOUNS, k=n_items)

    subtotal_cents = 0
    item_entries: list[tuple[str, int, int]] = []
    for name in chosen_items:
        qty = rng.randint(1, 6)
        unit_c = rng.randint(120, 14500)
        line_c = qty * unit_c
        subtotal_cents += line_c
        item_entries.append((name, qty, line_c))

    tax_cents = round(subtotal_cents * tax_rate)
    total_cents = subtotal_cents + tax_cents
    invoice_id = f"{rng.choice(('INV', 'POS', 'BIL', 'REC'))}-2026-{doc_idx:05d}"
    date_iso = f"2026-{rng.randint(1, 12):02d}-{rng.randint(1, 28):02d}"
    ink = rng.choice(_LIGHT_INK_TONES) if faded else rng.choice(_INK_TONES)
    paper = (
        rng.choice(("#f7f6f2", "#f4f2ea", "#ffffff")) if is_thermal else rng.choice(_PAPER_TINTS)
    )
    accent = rng.choice(_ACCENT_HEX)

    items_rows = [
        f"  [{name}], [{qty}], [{line_c / 100:,.2f}]," for name, qty, line_c in item_entries
    ]

    if is_thermal:
        side_m = rng.randint(105, 138) if variant == "thermal_narrow" else rng.randint(68, 96)
        fsize = rng.uniform(7.6, 8.8)
        tendered = ((total_cents // 500) + 1) * 500
        change = tendered - total_cents
        typ_source = f"""#set page(width: 512pt, height: 724pt, margin: (left: {side_m}pt, right: {side_m}pt, top: 22pt, bottom: 22pt), fill: rgb("{paper}"))
#set text(font: "DejaVu Sans Mono", size: {fsize:.1f}pt, fill: rgb("{ink}"))
#align(center)[
  *{vendor}* \\
  {addr} \\
  TERM #{rng.randint(10, 99)} · {invoice_id} · {date_iso} {rng.randint(7, 21):02d}:{rng.randint(0, 59):02d}
]
#line(length: 100%, stroke: 0.6pt + rgb("{ink}"))
#table(
  columns: (2.3fr, 0.45fr, 1fr),
  stroke: none,
  inset: 2.8pt,
  [*ITEM*], [*QTY*], [*AMT*],
{chr(10).join(items_rows)}
)
#line(length: 100%, stroke: (dash: "dashed", paint: rgb("{ink}"), thickness: 0.6pt))
#grid(
  columns: (1fr, auto),
  row-gutter: 3.5pt,
  [SUBTOTAL], [{currency} {subtotal_cents / 100:,.2f}],
  [VAT/TAX {tax_rate * 100:.2f}%], [{currency} {tax_cents / 100:,.2f}],
  [*TOTAL*], [*{currency} {total_cents / 100:,.2f}*],
  [TENDERED], [{currency} {tendered / 100:,.2f}],
  [CHANGE], [{currency} {change / 100:,.2f}],
)
#v(6pt)
#align(center)[{bars_typst(doc_idx * 19 + 3, 45, 24.0, ink)}]
#v(4pt)
#align(center)[AUTH {10000000 + doc_idx} · KEEP FOR RECORDS]
"""
    elif variant == "commercial_banner":
        font = rng.choice(_SERIF_FONTS)
        margin_pt = rng.randint(24, 38)
        typ_source = (
            typst_header(
                paper, font, rng.uniform(8.8, 10.0), ink_hex=ink, margin_spec=f"{margin_pt}pt"
            )
            + f"""
#box(fill: rgb("{accent}"), inset: 10pt, width: 100%)[
  #text(fill: white, size: 11.5pt, weight: "bold")[{vendor}] #h(1fr) #text(fill: white, weight: "bold")[INVOICE `{invoice_id}`]
]
#v(8pt)
#grid(
  columns: (1fr, 1fr),
  [*Remit To:* \\ {vendor} \\ {addr}],
  [#align(right)[*Issue Date:* {date_iso} \\ *Due:* Net {rng.choice((15, 30, 45))} \\ *Currency:* {currency}]],
)
#v(8pt)
#table(
  columns: (2.6fr, 0.55fr, 1fr),
  fill: (x, y) => if y == 0 {{ rgb("#e8eef6") }} else if calc.odd(y) {{ rgb("#f8fafc") }} else {{ none }},
  stroke: 0.45pt + rgb("#94a3b8"),
  inset: 4.5pt,
  [*Description*], [*Qty*], [*Amount ({currency})*],
{chr(10).join(items_rows)}
  [*Subtotal*], [], [{subtotal_cents / 100:,.2f}],
  [Tax ({tax_rate * 100:.2f}%)], [], [{tax_cents / 100:,.2f}],
  [*Total Due*], [], [*{total_cents / 100:,.2f}*],
)
#v(10pt)
Payment Reference: `{100000000 + doc_idx}` · IBAN `DE89370400440532013000`
#v(6pt)
#text(size: 8.0pt)[{unique_paragraph(rng, doc_idx, 0, sentences=2)}]
"""
        )
    elif variant == "utility_bill":
        margin_pt = rng.randint(24, 36)
        typ_source = (
            typst_header(
                paper,
                "DejaVu Sans Mono",
                rng.uniform(8.0, 9.0),
                ink_hex=ink,
                margin_spec=f"{margin_pt}pt",
            )
            + f"""
#grid(
  columns: (1fr, auto),
  [*{vendor}* \\ {addr} \\ ACCOUNT #{rng.randint(100000, 999999)}-{doc_idx % 97:02d}],
  [#box(stroke: 0.8pt + rgb("{ink}"), inset: 6pt)[*STATEMENT* \\ `{invoice_id}` \\ {date_iso}]],
)
#v(8pt)
#line(length: 100%, stroke: 0.7pt + rgb("{ink}"))
#table(
  columns: (2.5fr, 0.5fr, 1fr),
  stroke: (x: none, y: 0.35pt + rgb("#c4c8ce")),
  inset: 4pt,
  [*Metered Charge*], [*Units*], [*Charge ({currency})*],
{chr(10).join(items_rows)}
  [*Subtotal*], [], [{subtotal_cents / 100:,.2f}],
  [Levy / Tax ({tax_rate * 100:.2f}%)], [], [{tax_cents / 100:,.2f}],
  [*Balance Due*], [], [*{total_cents / 100:,.2f}*],
)
#v(10pt)
#box(stroke: (dash: "dashed", paint: rgb("{ink}"), thickness: 0.6pt), inset: 8pt, width: 100%)[
  *REMITTANCE STUB* #h(1fr) DUE: {currency} {total_cents / 100:,.2f} \\
  Detach and return with reference `{invoice_id}` before period close.
]
"""
        )
    else:
        font = rng.choice(_SERIF_FONTS)
        margin_pt = rng.randint(26, 42)
        typ_source = (
            typst_header(
                paper, font, rng.uniform(8.8, 10.2), ink_hex=ink, margin_spec=f"{margin_pt}pt"
            )
            + f"""
#grid(
  columns: (1fr, auto),
  [*{vendor}* \\ {addr}],
  [#align(right)[*COMMERCIAL INVOICE* \\ `{invoice_id}` \\ Date: {date_iso}]],
)
#v(8pt)
#line(length: 100%, stroke: 0.8pt + rgb("{ink}"))
#table(
  columns: (2.5fr, 0.6fr, 1fr),
  stroke: (x: none, y: 0.45pt + rgb("#aaaaaa")),
  inset: 5pt,
  [*Description*], [*Qty*], [*Amount ({currency})*],
{chr(10).join(items_rows)}
  [*Subtotal*], [], [{subtotal_cents / 100:,.2f}],
  [Sales Tax ({tax_rate * 100:.2f}%)], [], [{tax_cents / 100:,.2f}],
  [*Total Due*], [], [*{total_cents / 100:,.2f}*],
)
#v(8pt)
Reference Code: `{100000000 + doc_idx}` · Terms: Net 30 · IBAN DE89370400440532013000
"""
        )
    return typ_source, {
        "template": "invoice_receipt",
        "variant": variant,
        "thermal": is_thermal,
        "faded": faded,
        "invoice_id": invoice_id,
        "date_iso": date_iso,
        "total_minor_units": total_cents,
    }


def build_dense_legal_tax(doc_idx: int, rng: random.Random) -> tuple[str, dict]:
    ncols = rng.choice((1, 2, 2, 3))
    low_contrast = rng.random() < 0.20
    ink = rng.choice(_LIGHT_INK_TONES) if low_contrast else rng.choice(_INK_TONES)
    paper = rng.choice(_PAPER_TINTS)
    font = rng.choice(ALL_LATIN_FONTS)
    fsize = rng.uniform(7.2, 8.6) if ncols >= 2 else rng.uniform(8.4, 9.6)
    margin_pt = rng.randint(18, 34)
    topic = rng.choice(_LEGAL_TOPICS)
    form_code = f"FORM MD-{100 + (doc_idx % 890)}"

    n_clauses = rng.randint(5, 8)
    clauses = []
    for c in range(1, n_clauses + 1):
        tin = f"{rng.randint(10, 99)}-{rng.randint(1000000, 9999999)}"
        amt = rng.randint(1000, 185000) / 100.0
        para = unique_paragraph(rng, doc_idx, c, sentences=2)
        clauses.append(
            f"*Clause {c}.{rng.randint(1, 9)}* (Ref {tin}, {rng.choice(CURRENCIES)} {amt:,.2f}): {para}"
        )
    body = "\n\n".join(clauses)
    col_block = f"#columns({ncols}, gutter: 12pt)[\n{body}\n]" if ncols > 1 else body

    row_count = rng.randint(3, 6)
    sched_rows = []
    for r_i in range(row_count):
        tag = chr(ord("A") + r_i)
        sched_rows.append(
            f"  [{r_i + 1}{tag.lower()}], [TX-{doc_idx:04d}-{tag}], "
            f"[{rng.randint(5000, 190000) / 100:,.2f}], [{rng.randint(400, 19000) / 100:,.2f}],"
        )

    typ_source = (
        typst_header(paper, font, fsize, ink_hex=ink, margin_spec=f"{margin_pt}pt")
        + f"""
#box(stroke: 0.8pt + rgb("{ink}"), inset: 6pt, width: 100%)[
  *{form_code} · {topic.upper()}* #h(1fr) *DOC-{doc_idx:05d}*
]
#v(5pt)
#grid(
  columns: (1fr, 1fr, 1fr),
  gutter: 6pt,
  [#box(stroke: 0.4pt + rgb("{ink}"), inset: 3pt, width: 100%)[Filing Year: 2026]],
  [#box(stroke: 0.4pt + rgb("{ink}"), inset: 3pt, width: 100%)[Status: {"[X] Verified" if doc_idx % 2 == 0 else "[ ] Pending"}]],
  [#box(stroke: 0.4pt + rgb("{ink}"), inset: 3pt, width: 100%)[Jurisdiction: Zone {(doc_idx % 12) + 1}]],
)
#v(6pt)
{col_block}
#v(6pt)
#table(
  columns: (0.6fr, 1.2fr, 1fr, 1fr),
  stroke: 0.4pt + rgb("{ink}"),
  inset: 3pt,
  [*Line*], [*Schedule Code*], [*Basis*], [*Withheld*],
{chr(10).join(sched_rows)}
)
#v(6pt)
#grid(
  columns: (1fr, 1fr),
  column-gutter: 18pt,
  [Authorized Signatory: #line(length: 70%, stroke: 0.5pt + rgb("{ink}"))],
  [Date (ISO-8601): 2026-{rng.randint(1, 12):02d}-{rng.randint(1, 28):02d}],
)
"""
    )
    return typ_source, {
        "template": "dense_legal_tax",
        "columns": ncols,
        "low_contrast": low_contrast,
        "doc_ref": f"DOC-{doc_idx:05d}",
    }


def build_financial_statement(doc_idx: int, rng: random.Random) -> tuple[str, dict]:
    style = rng.choice(("borderless", "full_grid", "horizontal_rules", "zebra_shaded"))
    borderless = style == "borderless"
    stroke_rule = {
        "borderless": "none",
        "full_grid": '0.4pt + rgb("#9ca3af")',
        "horizontal_rules": '(x: none, y: 0.45pt + rgb("#b0b6be"))',
        "zebra_shaded": '0.35pt + rgb("#cbd5e1")',
    }[style]
    fill_rule = (
        'fill: (x, y) => if y == 0 { rgb("#e2e8f0") } else if calc.odd(y) { rgb("#f8fafc") } else { none },'
        if style == "zebra_shaded"
        else ""
    )
    font = rng.choice(ALL_LATIN_FONTS)
    paper = rng.choice(_PAPER_TINTS)
    ink = rng.choice(_INK_TONES)
    currency = rng.choice(CURRENCIES)
    margin_pt = rng.randint(22, 38)
    n_rows = rng.randint(9, 15)
    accts = rng.sample(ACCOUNT_NAMES, k=min(n_rows, len(ACCOUNT_NAMES)))

    rows = []
    total_q1 = 0
    total_q2 = 0
    for r, acct in enumerate(accts):
        q1 = rng.randint(12000, 340000)
        q2 = rng.randint(12000, 340000)
        total_q1 += q1
        total_q2 += q2
        var_pct = ((q2 - q1) / max(q1, 1)) * 100.0
        rows.append(
            f"  [{4000 + r * 10} · {acct}], [{q1 / 100:,.2f}], [{q2 / 100:,.2f}], [{var_pct:+.1f}%],"
        )
    note = unique_paragraph(rng, doc_idx, 0, sentences=2)
    typ_source = (
        typst_header(paper, font, rng.uniform(8.2, 9.4), ink_hex=ink, margin_spec=f"{margin_pt}pt")
        + f"""
*CONSOLIDATED FINANCIAL STATEMENT · FY2026-Q{(doc_idx % 4) + 1}* #h(1fr) *LEDGER #{doc_idx:05d}*
#line(length: 100%, stroke: 1pt + rgb("{ink}"))
#v(6pt)
#table(
  columns: (2.4fr, 1fr, 1fr, 0.8fr),
  {fill_rule}
  stroke: {stroke_rule},
  inset: 4.2pt,
  [*Account Line*], [*Q1 ({currency})*], [*Q2 ({currency})*], [*Delta*],
{chr(10).join(rows)}
  [*Total Consolidated*], [*{total_q1 / 100:,.2f}*], [*{total_q2 / 100:,.2f}*], [*{((total_q2 - total_q1) / max(total_q1, 1)) * 100.0:+.1f}%*],
)
#v(8pt)
*Audit Footnote:* {note}
"""
    )
    return typ_source, {
        "template": "financial_statement",
        "table_style": style,
        "borderless_table": borderless,
        "total_q1_minor": total_q1,
        "total_q2_minor": total_q2,
    }


def build_book_spread(doc_idx: int, rng: random.Random) -> tuple[str, dict]:
    left_p = (doc_idx * 2) + 11
    right_p = left_p + 1
    chapter_num = rng.randint(1, 24)
    ch_title = rng.choice(CHAPTER_TITLES)
    book_title = rng.choice(CHAPTER_TITLES)
    font = rng.choice(_SERIF_FONTS)
    fsize = rng.uniform(8.0, 9.4)
    paper = rng.choice(("#fcfbf8", "#faf6ee", "#f7f4ec", "#ffffff"))
    ink = rng.choice(_INK_TONES)
    margin_pt = rng.randint(20, 34)
    gutter_pt = rng.randint(12, 22)

    # Every paragraph on both left and right pages is uniquely synthesized (ZERO cloning!).
    n_left = rng.randint(4, 6)
    n_right = rng.randint(4, 6)
    left_blocks = []
    for i in range(n_left):
        p_txt = unique_paragraph(rng, doc_idx, i + 1, sentences=rng.randint(2, 3))
        if i == 0 and rng.random() < 0.65:
            left_blocks.append(
                f"== {chapter_num}.{rng.randint(1, 6)} {rng.choice(CHAPTER_TITLES)}\n\n{p_txt}"
            )
        else:
            left_blocks.append(f"*§{chapter_num}.{i + 1}* {p_txt}")

    right_blocks = []
    for i in range(n_right):
        p_txt = unique_paragraph(rng, doc_idx, n_left + i + 1, sentences=rng.randint(2, 3))
        if i == 1 and rng.random() < 0.50:
            right_blocks.append(
                f'#box(fill: rgb("#f3f1ea"), inset: 6pt, stroke: (left: 1.5pt + rgb("#64748b")))[*Note:* _{p_txt}_]'
            )
        else:
            right_blocks.append(f"*§{chapter_num}.{n_left + i + 1}* {p_txt}")

    footnote = f"1. Reference table {chapter_num}-{rng.randint(1, 9)}, archived on 2026-{rng.randint(1, 12):02d}-{rng.randint(1, 28):02d}."
    typ_source = (
        typst_header(paper, font, fsize, ink_hex=ink, margin_spec=f"{margin_pt}pt")
        + f"""
#grid(
  columns: (1fr, {gutter_pt}pt, 1fr),
  [
    #text(size: 7.4pt)[_Chapter {chapter_num}: {ch_title}_] #h(1fr) #text(size: 7.4pt)[{left_p}]
    #line(length: 100%, stroke: 0.4pt + rgb("{ink}"))
    #v(5pt)
    {chr(10).join(b + chr(10) for b in left_blocks)}
    #v(6pt)
    #line(length: 40%, stroke: 0.3pt + rgb("#888888"))
    #text(size: 7.0pt)[{footnote}]
  ],
  [
    #align(center)[#line(angle: 90deg, length: 610pt, stroke: 0.8pt + rgb("#c8c4bc"))]
  ],
  [
    #text(size: 7.4pt)[{right_p}] #h(1fr) #text(size: 7.4pt)[_{book_title}_]
    #line(length: 100%, stroke: 0.4pt + rgb("{ink}"))
    #v(5pt)
    {chr(10).join(b + chr(10) for b in right_blocks)}
  ],
)
"""
    )
    return typ_source, {
        "template": "book_spread",
        "chapter": chapter_num,
        "unique_paragraphs": n_left + n_right,
        "pages": [left_p, right_p],
    }


def build_barcode_sheet(doc_idx: int, rng: random.Random) -> tuple[str, dict]:
    layout = rng.choice(("grid_2x2", "shipping_label", "inventory_picklist"))
    payload_128 = f"MD-{doc_idx:05d}-{rng.randint(1000, 9999)}"
    ean_digits = "".join(str(rng.randint(0, 9)) for _ in range(12))
    chk = (
        10 - (sum(int(d) * (1 if i % 2 == 0 else 3) for i, d in enumerate(ean_digits)) % 10)
    ) % 10
    ean13 = ean_digits + str(chk)
    paper = rng.choice(_PAPER_TINTS)
    ink = rng.choice(("#000000", "#111111", "#1e293b"))
    vendor, addr = rng.choice(VENDORS)

    if layout == "shipping_label":
        typ_source = (
            typst_header(paper, "DejaVu Sans Mono", 8.5, ink_hex=ink, margin_spec="24pt")
            + f"""
#box(stroke: 1.2pt + rgb("{ink}"), inset: 10pt, width: 100%)[
  #grid(
    columns: (1fr, auto),
    [*PRIORITY FREIGHT WAYBILL* \\ FROM: {vendor} \\ {addr}],
    [#text(size: 14pt, weight: "bold")[ZONE {(doc_idx % 9) + 1}{(chr(65 + (doc_idx % 6)))}]],
  )
  #line(length: 100%, stroke: 0.8pt)
  #v(6pt)
  *TRACKING (CODE-128):* `{payload_128}` \\
  #v(4pt)
  {bars_typst(doc_idx * 17 + 1, 79, 58.0, ink)}
  #v(10pt)
  #grid(
    columns: (1fr, auto),
    [
      *CONSIGNEE:* ARCHIVE RECEIVING BAY #{rng.randint(1, 24)} \\
      *WEIGHT:* {rng.uniform(0.4, 24.5):.2f} kg · *PCS:* {rng.randint(1, 8)} \\
      *EAN-13:* `{ean13}` \\
      #v(4pt)
      {bars_typst(doc_idx * 17 + 2, 55, 36.0, ink)}
    ],
    [{qr_matrix_typst(doc_idx * 17 + 3, 21, 3.8, ink)}],
  )
]
#v(12pt)
*Handling Notes:* {unique_paragraph(rng, doc_idx, 0, sentences=2)}
"""
        )
    elif layout == "inventory_picklist":
        pick_rows = []
        for k in range(5):
            sku = f"SKU-{rng.randint(10000, 99999)}"
            pick_rows.append(
                f"  [`{sku}`], [{rng.choice(ITEM_NOUNS)}], [{rng.randint(1, 18)}], [{bars_typst(doc_idx * 31 + k, 33, 18.0, ink)}],"
            )
        typ_source = (
            typst_header(paper, "DejaVu Sans Mono", 8.0, ink_hex=ink, margin_spec="22pt")
            + f"""
*WAREHOUSE PICK LIST · BATCH `{payload_128}`* #h(1fr) *EAN `{ean13}`*
#v(8pt)
#table(
  columns: (0.9fr, 1.5fr, 0.4fr, 1.5fr),
  stroke: 0.4pt + rgb("#94a3b8"),
  inset: 4pt,
  [*SKU*], [*Item*], [*Qty*], [*Scan Strip*],
{chr(10).join(pick_rows)}
)
#v(10pt)
#grid(
  columns: (auto, 1fr),
  column-gutter: 14pt,
  [{qr_matrix_typst(doc_idx * 17 + 9, 21, 3.4, ink)}],
  [*Batch Audit Verification:* \\ {unique_paragraph(rng, doc_idx, 1, sentences=2)}],
)
"""
        )
    else:
        typ_source = (
            typst_header(paper, "DejaVu Sans Mono", 8.5, ink_hex=ink, margin_spec="26pt")
            + f"""
*MULTI-SYMBOLOGY BARCODE VERIFICATION SHEET · #{doc_idx:05d}*
#v(10pt)
#grid(
  columns: (1fr, 1fr),
  row-gutter: 18pt,
  column-gutter: 16pt,
  [
    *EAN-13:* `{ean13}` \\
    {bars_typst(doc_idx * 13 + 1, 59, 48.0, ink)}
  ],
  [
    *Code 128:* `{payload_128}` \\
    {bars_typst(doc_idx * 13 + 2, 67, 48.0, ink)}
  ],
  [
    *QR Code:* `https://macrodoc.invalid/doc/{doc_idx:05d}` \\
    {qr_matrix_typst(doc_idx * 13 + 3, 21, 3.6, ink)}
  ],
  [
    *DataMatrix / PDF417 Region:* `{payload_128}-DM` \\
    {bars_typst(doc_idx * 13 + 4, 53, 22.0, ink)}
    #v(4pt)
    {bars_typst(doc_idx * 13 + 5, 53, 22.0, ink)}
  ],
)
"""
        )
    return typ_source, {
        "template": "barcode_sheet",
        "layout": layout,
        "ean13": ean13,
        "code128": payload_128,
    }


def build_specimen_id_mrz(doc_idx: int, rng: random.Random) -> tuple[str, dict]:
    doc_num = f"MD{doc_idx:07d}"
    doc_chk = icao_check_digit(doc_num)
    dob = f"{rng.randint(65, 99):02d}{rng.randint(1, 12):02d}{rng.randint(1, 28):02d}"
    dob_chk = icao_check_digit(dob)
    exp = f"{rng.randint(28, 35):02d}{rng.randint(1, 12):02d}{rng.randint(1, 28):02d}"
    exp_chk = icao_check_digit(exp)
    line1 = f"I<UTO{doc_num}{doc_chk}" + "<" * 15
    comp = f"{doc_num}{doc_chk}" + "<" * 15 + f"{dob}{dob_chk}{exp}{exp_chk}" + "<" * 11
    comp_chk = icao_check_digit(comp)
    sex = rng.choice(["F", "M"])
    line2 = f"{dob}{dob_chk}{sex}{exp}{exp_chk}UTO" + "<" * 11 + comp_chk
    line3 = f"SPECIMEN<<ARCHIVAL<{doc_idx:05d}"[:30].ljust(30, "<")

    accent = rng.choice(_ACCENT_HEX)
    v_off = rng.randint(30, 150)
    card_bg = rng.choice(("#edf2f7", "#f0fdf4", "#fefce8", "#f5f3ff"))
    typ_source = (
        typst_header(rng.choice(("#f5f7fa", "#ffffff", "#f1f5f9")), "DejaVu Sans Mono", 8.8)
        + f"""
#align(center)[
  #v({v_off}pt)
  #box(
    width: 348pt,
    height: 220pt,
    radius: 10pt,
    fill: rgb("{card_bg}"),
    stroke: 1.2pt + rgb("{accent}"),
    inset: 14pt,
  )[
    #box(fill: rgb("{accent}"), inset: 5pt, width: 100%)[
      #text(size: 9.5pt, weight: "bold", fill: white)[REPUBLIC OF UTOPIA · SPECIMEN ID-1 CREDENTIAL]
    ]
    #v(8pt)
    #grid(
      columns: (72pt, 1fr),
      column-gutter: 12pt,
      [#rect(width: 68pt, height: 84pt, fill: rgb("#cbd5e1"), stroke: 0.6pt)[#align(center + horizon)[SPECIMEN]]],
      [
        *SURNAME:* SPECIMEN \\
        *GIVEN:* ARCHIVAL {doc_idx:05d} \\
        *DOC NO:* {doc_num} · *SEX:* {sex} \\
        *DOB:* 19{dob[:2]}-{dob[2:4]}-{dob[4:6]} · *EXP:* 20{exp[:2]}-{exp[2:4]}-{exp[4:6]}
      ],
    )
    #v(10pt)
    #box(fill: rgb("#ffffff"), inset: 6pt, width: 100%)[
      #text(size: 8.6pt)[`{line1}` \\ `{line2}` \\ `{line3}`]
    ]
  ]
]
"""
    )
    return typ_source, {"template": "specimen_id_mrz", "mrz": [line1, line2, line3]}


def build_annotated_sheet(doc_idx: int, rng: random.Random) -> tuple[str, dict]:
    bars = [rng.randint(18, 96) for _ in range(rng.randint(5, 8))]
    bar_hex = rng.choice(("#3b82f6", "#0ea5e9", "#10b981", "#6366f1", "#f59e0b"))
    stamp_hex = rng.choice(("#b91c1c", "#1d4ed8", "#15803d"))
    stamp_ang = rng.randint(-18, 14)
    stamp_lbl = rng.choice(("VERIFIED", "APPROVED", "REVIEWED", "ARCHIVED"))
    hi_rgb = rng.choice(("255, 244, 117, 160", "165, 243, 252, 160", "254, 205, 211, 150"))
    paper = rng.choice(_PAPER_TINTS)
    ink = rng.choice(_INK_TONES)
    font = rng.choice(_SERIF_FONTS)

    chart_bars = ", ".join(
        f'box(width: 22pt, height: {val}pt, fill: rgb("{bar_hex}"), stroke: 0.5pt)' for val in bars
    )
    p1 = unique_paragraph(rng, doc_idx, 1, sentences=2)
    p2 = unique_paragraph(rng, doc_idx, 2, sentences=2)
    typ_source = (
        typst_header(
            paper, font, rng.uniform(8.8, 9.8), ink_hex=ink, margin_spec=f"{rng.randint(24, 36)}pt"
        )
        + f"""
#grid(
  columns: (1fr, auto),
  [*FIELD INSPECTION LOG · SHEET #{doc_idx:05d}* \\ Station {(doc_idx % 16) + 1} · {rng.choice(VENDORS)[0]}],
  [#rotate({stamp_ang}deg)[#box(stroke: 1.8pt + rgb("{stamp_hex}"), inset: 5pt)[#text(fill: rgb("{stamp_hex}"), weight: "bold")[{stamp_lbl} · {doc_idx:04d}]]]],
)
#v(8pt)
{p1}
#v(6pt)
Measured clearance: #box(fill: rgb({hi_rgb}), inset: 2pt)[*{rng.uniform(8.5, 22.0):.1f} mm nominal*] across primary baseline.
#v(6pt)
Pencil note (2H): #text(fill: rgb("#646970"), style: "italic")[Verify corner warp residual and check column #{rng.randint(2, 6)} before archival commit.]
#line(length: 68%, stroke: 0.8pt + rgb("#646970"))
#v(10pt)
*Measured Distribution Profile:*
#v(5pt)
#box(stroke: 0.6pt + rgb("#64748b"), inset: 10pt)[
  #stack(dir: ltr, spacing: 9pt, {chart_bars})
]
#v(10pt)
{p2}
#v(6pt)
Checklist: [X] Margin clear · [X] Barcode intact · [{"X" if doc_idx % 2 == 0 else " "}] Low-glare pass
"""
    )
    return typ_source, {"template": "annotated_sheet", "chart_bars": bars}


def build_multilingual_prose(doc_idx: int, rng: random.Random) -> tuple[str, dict]:
    # Clean-room CC0-1.0 synthetic multilingual prose using bundled Nix OFL/LPPL/PD fonts.
    # Keeps ZH/JA/KO lines solidly inside rows 28%..48% on 724pt page for CJK ink verification.
    date_iso = f"2026-{rng.randint(1, 12):02d}-{rng.randint(1, 28):02d}"
    cny_amount = f"{rng.randint(1000, 99999) / 100:.2f}"
    eur_amount = f"{rng.randint(100, 9999) / 100:.2f}"
    paper = rng.choice(_PAPER_TINTS)
    ink = rng.choice(_INK_TONES)
    font = rng.choice(_SERIF_FONTS)

    en_line = unique_paragraph(rng, doc_idx, 1, sentences=1)
    de_line = f"Prüfprotokoll Nr. {doc_idx:05d}: Die geometrische Entzerrung bewahrt Falzkanten und Beträge wie EUR {eur_amount}."
    fr_line = f"Résumé technique #{doc_idx:04d} : chaque page numérisée conserve l'alignement des lignes et l'intégrité des chiffres."
    es_line = f"Registro documental {doc_idx:05d}: la calibración óptica mantiene la continuidad del papel en la fecha {date_iso}."
    zh_line = f'#text(font: "Noto Sans CJK SC", size: 9.4pt)[归档编号 ZH-{doc_idx:05d}\uff1a光学几何校正保持纸张边界清晰、折痕定位准确与金额 CNY {cny_amount} 零幻觉精确还原。]'
    ja_line = f'#text(font: "Noto Sans CJK JP", size: 9.4pt)[文書管理番号 JP-{doc_idx:05d}\uff1a物理紙面の歪み補正後も、文字輪郭・罫線・日付 {date_iso} の判読性を損なわない。]'
    ko_line = f'#text(font: "Noto Sans CJK KR", size: 9.4pt)[문서 보존 코드 KR-{doc_idx:05d}: 광학 왜곡 보정 및 무손실 이진화 이후에도 원본 숫자와 표기 일자 {date_iso} 가 정확히 유지됩니다.]'
    el_line = (
        f"Αρχειακή καταγραφή {doc_idx:04d}: διατήρηση γεωμετρίας σελίδας και οπτικής αντίθεσης."
    )
    ru_line = f"Архивный документ № {doc_idx:05d}: геометрическая коррекция сохраняет точность линий и цифр."
    extra_en = unique_paragraph(rng, doc_idx, 2, sentences=2)

    typ_source = (
        typst_header(paper, font, 9.2, ink_hex=ink, margin_spec="26pt")
        + f"""
= Multilingual Clean-Room CC0-1.0 Record (`{doc_idx:05d}`)
#v(4pt)
*English (EN):* {en_line}

*Deutsch (DE):* {de_line}

*Français (FR):* {fr_line}

*中文 (ZH):* {zh_line}

*日本語 (JA):* {ja_line}

*한국어 (KO):* {ko_line}

*Español (ES):* {es_line}

*Ελληνικά (EL):* {el_line}

*Русский (RU):* {ru_line}

#v(6pt)
#box(stroke: 0.45pt + rgb("#94a3b8"), inset: 6pt, width: 100%)[
  *Technical Appendix:* {extra_en}
]
#v(6pt)
#text(font: "DejaVu Sans Mono", size: 8.4pt)[
  CHECKSUM-SEED: 2026-{doc_idx:05d} · ISO-DATE: {date_iso} · REF: EUR {eur_amount}
]
"""
    )
    return typ_source, {
        "template": "multilingual_prose",
        "scripts": ["Latin", "Greek", "Cyrillic", "CJK"],
    }


BUILDERS = (
    build_invoice_receipt,
    build_dense_legal_tax,
    build_financial_statement,
    build_book_spread,
    build_barcode_sheet,
    build_specimen_id_mrz,
    build_annotated_sheet,
    build_multilingual_prose,
)
