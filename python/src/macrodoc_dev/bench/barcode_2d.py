# SPDX-License-Identifier: MPL-2.0
"""Clean-room 2D barcode SVG encoders (QR Code, DataMatrix ECC 200, PDF417)."""

from __future__ import annotations

import math
from collections.abc import Callable, Sequence

from macrodoc_dev.bench.barcode_1d import bars_to_svg
from macrodoc_dev.bench.pdf417_table import PDF417_CODEWORD_TABLE


def matrix_to_svg(
    matrix: Sequence[Sequence[int]],
    module_px: float = 6.0,
    quiet_modules: int = 6,
) -> str:
    """Renders a 2D 0/1 module matrix into an SVG with crisp square modules."""
    rows = len(matrix)
    cols = len(matrix[0]) if rows else 0
    width = (cols + 2 * quiet_modules) * module_px
    height = (rows + 2 * quiet_modules) * module_px
    parts: list[str] = [f'<rect width="{width:.2f}" height="{height:.2f}" fill="#FFFFFF"/>']
    for r in range(rows):
        c = 0
        while c < cols:
            if matrix[r][c]:
                start = c
                while c < cols and matrix[r][c]:
                    c += 1
                x = (start + quiet_modules) * module_px
                y = (r + quiet_modules) * module_px
                w = (c - start) * module_px
                parts.append(
                    f'<rect x="{x:.2f}" y="{y:.2f}" width="{w:.2f}" height="{module_px + 0.02:.2f}" fill="#000000"/>'
                )
            else:
                c += 1
    body = "\n  ".join(parts)
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width:.2f}" height="{height:.2f}" '
        f'viewBox="0 0 {width:.2f} {height:.2f}">\n  {body}\n</svg>\n'
    )


# ---------------------------------------------------------------------------
# QR Code (ISO/IEC 18004, Byte mode, ECC Level M, Versions 1..6)
# ---------------------------------------------------------------------------

_QR_GF_EXP = [0] * 512
_QR_GF_LOG = [0] * 256
_x = 1
for _i in range(255):
    _QR_GF_EXP[_i] = _x
    _QR_GF_LOG[_x] = _i
    _x <<= 1
    if _x & 0x100:
        _x ^= 0x11D
for _i in range(255, 512):
    _QR_GF_EXP[_i] = _QR_GF_EXP[_i - 255]


def _qr_gf_mul(a: int, b: int) -> int:
    if a == 0 or b == 0:
        return 0
    return _QR_GF_EXP[_QR_GF_LOG[a] + _QR_GF_LOG[b]]


def _qr_rs_gen(ec_len: int) -> list[int]:
    poly = [1]
    for i in range(ec_len):
        factor = [1, _QR_GF_EXP[i]]
        nxt = [0] * (len(poly) + 1)
        for j, a in enumerate(poly):
            for k, b in enumerate(factor):
                nxt[j + k] ^= _qr_gf_mul(a, b)
        poly = nxt
    return poly


def _qr_rs_remainder(data: Sequence[int], ec_len: int) -> list[int]:
    gen = _qr_rs_gen(ec_len)
    rem = list(data) + [0] * ec_len
    for i in range(len(data)):
        coef = rem[i]
        if coef != 0:
            for j in range(1, len(gen)):
                rem[i + j] ^= _qr_gf_mul(gen[j], coef)
    return rem[len(data) :]


# (version, total_codewords, ec_per_block, blocks_group1, data_per_g1, blocks_group2, data_per_g2, align_coords)
_QR_SPECS_M: tuple[tuple[int, int, int, int, int, int, int, tuple[int, ...]], ...] = (
    (1, 26, 10, 1, 16, 0, 0, ()),
    (2, 44, 16, 1, 28, 0, 0, (6, 18)),
    (3, 70, 26, 1, 44, 0, 0, (6, 22)),
    (4, 100, 18, 2, 32, 0, 0, (6, 26)),
    (5, 134, 24, 2, 43, 0, 0, (6, 30)),
    (6, 172, 16, 4, 27, 0, 0, (6, 34)),
)


def _qr_format_bits(mask: int) -> int:
    # ECC Level M = 0b00
    data = (0 << 3) | mask
    rem = data << 10
    gen = 0b10100110111
    for bit in range(14, 9, -1):
        if rem & (1 << bit):
            rem ^= gen << (bit - 10)
    return ((data << 10) | rem) ^ 0b101010000010010


_QR_MASK_FNS: tuple[Callable[[int, int], bool], ...] = (
    lambda r, c: (r + c) % 2 == 0,
    lambda r, _c: r % 2 == 0,
    lambda _r, c: c % 3 == 0,
    lambda r, c: (r + c) % 3 == 0,
    lambda r, c: ((r // 2) + (c // 3)) % 2 == 0,
    lambda r, c: ((r * c) % 2 + (r * c) % 3) == 0,
    lambda r, c: (((r * c) % 2) + ((r * c) % 3)) % 2 == 0,
    lambda r, c: (((r + c) % 2) + ((r * c) % 3)) % 2 == 0,
)


def _qr_mask_fn(mask: int, r: int, c: int) -> bool:
    return _QR_MASK_FNS[mask](r, c)


def _qr_line_run_penalty(line: Sequence[int]) -> int:
    score = 0
    run = 1
    for i in range(1, len(line)):
        if line[i] == line[i - 1]:
            run += 1
        else:
            if run >= 5:
                score += 3 + (run - 5)
            run = 1
    if run >= 5:
        score += 3 + (run - 5)
    return score


def _qr_penalty(grid: list[list[int]]) -> int:
    n = len(grid)
    score = sum(_qr_line_run_penalty(row) for row in grid)
    score += sum(_qr_line_run_penalty([grid[r][c] for r in range(n)]) for c in range(n))
    for r in range(n - 1):
        for c in range(n - 1):
            v = grid[r][c]
            if v == grid[r][c + 1] == grid[r + 1][c] == grid[r + 1][c + 1]:
                score += 3
    for r in range(n):
        row_str = "".join("1" if x else "0" for x in grid[r])
        score += 40 * (row_str.count("10111010000") + row_str.count("00001011101"))
    for c in range(n):
        col_str = "".join("1" if grid[r][c] else "0" for r in range(n))
        score += 40 * (col_str.count("10111010000") + col_str.count("00001011101"))
    dark = sum(sum(row) for row in grid)
    pct = (dark * 100) / (n * n)
    score += int(min(abs(int(pct // 5) * 5 - 50), abs(math.ceil(pct / 5) * 5 - 50)) / 5) * 10
    return score


def _qr_encode_stream(
    raw: bytes,
    spec: tuple[int, int, int, int, int, int, int, tuple[int, ...]],
) -> list[int]:
    _ver, _tot, ec_len, g1_blk, g1_len, g2_blk, g2_len, _align = spec
    data_cap = g1_blk * g1_len + g2_blk * g2_len
    bits: list[int] = [0, 1, 0, 0]
    bits.extend((len(raw) >> b) & 1 for b in range(7, -1, -1))
    bits.extend((byte >> b) & 1 for byte in raw for b in range(7, -1, -1))
    max_bits = data_cap * 8
    bits.extend([0] * min(4, max_bits - len(bits)))
    while len(bits) % 8 != 0:
        bits.append(0)
    codewords = [sum(bits[i + b] << (7 - b) for b in range(8)) for i in range(0, len(bits), 8)]
    pad_bytes = (0xEC, 0x11)
    p_idx = 0
    while len(codewords) < data_cap:
        codewords.append(pad_bytes[p_idx % 2])
        p_idx += 1

    blocks_data: list[list[int]] = []
    blocks_ec: list[list[int]] = []
    pos = 0
    for count, blen in ((g1_blk, g1_len), (g2_blk, g2_len)):
        for _ in range(count):
            blk = codewords[pos : pos + blen]
            pos += blen
            blocks_data.append(blk)
            blocks_ec.append(_qr_rs_remainder(blk, ec_len))

    max_d = max(len(b) for b in blocks_data)
    interleaved = [b[i] for i in range(max_d) for b in blocks_data if i < len(b)]
    interleaved.extend(ec[i] for i in range(ec_len) for ec in blocks_ec)
    return [(cw >> b) & 1 for cw in interleaved for b in range(7, -1, -1)]


def _qr_place_finder(base: list[list[int]], r0: int, c0: int) -> None:
    n = len(base)
    for dr in range(-1, 8):
        for dc in range(-1, 8):
            r, c = r0 + dr, c0 + dc
            if 0 <= r < n and 0 <= c < n:
                in_pattern = (
                    0 <= dr <= 6
                    and 0 <= dc <= 6
                    and (dr in (0, 6) or dc in (0, 6) or (2 <= dr <= 4 and 2 <= dc <= 4))
                )
                base[r][c] = 1 if in_pattern else 0


def _qr_place_alignment(base: list[list[int]], align: tuple[int, ...]) -> None:
    for r0 in align:
        for c0 in align:
            if base[r0][c0] != -1:
                continue
            for dr in range(-2, 3):
                for dc in range(-2, 3):
                    base[r0 + dr][c0 + dc] = (
                        1 if (abs(dr) == 2 or abs(dc) == 2 or (dr == 0 and dc == 0)) else 0
                    )


def _qr_init_base_grid(ver: int, align: tuple[int, ...]) -> list[list[int]]:
    n = 17 + 4 * ver
    base = [[-1] * n for _ in range(n)]
    for r0, c0 in ((0, 0), (0, n - 7), (n - 7, 0)):
        _qr_place_finder(base, r0, c0)
    _qr_place_alignment(base, align)

    for i in range(8, n - 8):
        if base[6][i] == -1:
            base[6][i] = 1 if i % 2 == 0 else 0
        if base[i][6] == -1:
            base[i][6] = 1 if i % 2 == 0 else 0
    base[4 * ver + 9][8] = 1

    # Reserve format info cells
    for i in range(9):
        if base[8][i] == -1:
            base[8][i] = 0
        if base[i][8] == -1:
            base[i][8] = 0
    for i in range(8):
        if base[8][n - 1 - i] == -1:
            base[8][n - 1 - i] = 0
        if i < 7 and base[n - 1 - i][8] == -1:
            base[n - 1 - i][8] = 0
    return base


def _qr_place_data_bits(base: list[list[int]], stream_bits: list[int]) -> list[list[bool]]:
    n = len(base)
    data_mask = [[False] * n for _ in range(n)]
    bit_i = 0
    c = n - 1
    up = True
    while c > 0:
        if c == 6:
            c -= 1
        r_seq = range(n - 1, -1, -1) if up else range(n)
        for r in r_seq:
            for dc in (0, -1):
                cc = c + dc
                if base[r][cc] == -1:
                    bit = stream_bits[bit_i] if bit_i < len(stream_bits) else 0
                    bit_i += 1
                    base[r][cc] = bit
                    data_mask[r][cc] = True
        up = not up
        c -= 2
    return data_mask


def _qr_apply_format(cand: list[list[int]], mask: int) -> None:
    n = len(cand)
    fmt = _qr_format_bits(mask)
    for i in range(6):
        bit = (fmt >> (14 - i)) & 1
        cand[8][i] = bit
        cand[n - 1 - i][8] = bit
    cand[8][7] = (fmt >> 8) & 1
    cand[n - 7][8] = (fmt >> 8) & 1
    cand[8][8] = (fmt >> 7) & 1
    cand[8][n - 8] = (fmt >> 7) & 1
    cand[7][8] = (fmt >> 6) & 1
    cand[8][n - 7] = (fmt >> 6) & 1
    for i in range(6):
        bit = (fmt >> (5 - i)) & 1
        cand[5 - i][8] = bit
        cand[8][n - 6 + i] = bit


def encode_qr_svg(payload: str) -> str:
    raw = payload.encode("utf-8")
    spec = None
    for cand in _QR_SPECS_M:
        data_cap = cand[3] * cand[4] + cand[5] * cand[6]
        if len(raw) + 2 <= data_cap:
            spec = cand
            break
    if spec is None:
        raise ValueError(f"QR payload too long ({len(raw)} bytes > v6-M capacity)")

    stream_bits = _qr_encode_stream(raw, spec)
    base = _qr_init_base_grid(spec[0], spec[7])
    data_mask = _qr_place_data_bits(base, stream_bits)
    n = len(base)

    best_grid: list[list[int]] | None = None
    best_score = 10**9
    for m in range(8):
        cand = [row[:] for row in base]
        for r in range(n):
            for cc in range(n):
                if data_mask[r][cc] and _qr_mask_fn(m, r, cc):
                    cand[r][cc] ^= 1
        _qr_apply_format(cand, m)
        sc = _qr_penalty(cand)
        if sc < best_score:
            best_score = sc
            best_grid = cand

    if best_grid is None:
        raise RuntimeError("QR mask evaluation failed to produce a grid")
    return matrix_to_svg(best_grid, module_px=6.0, quiet_modules=5)


# ---------------------------------------------------------------------------
# DataMatrix ECC 200 (ISO/IEC 16022, square single-region 12x12 .. 26x26)
# ---------------------------------------------------------------------------

_DM_MOD = 0x12D
_DM_LOG = [0] * 256
_DM_ALOG = [0] * 255
_dp = 1
for _di in range(255):
    _DM_LOG[_dp] = _di
    _DM_ALOG[_di] = _dp
    _dp *= 2
    if _dp >= 256:
        _dp ^= _DM_MOD

_DM_FACTORS: dict[int, tuple[int, ...]] = {
    10: (28, 24, 185, 166, 223, 248, 116, 255, 110, 61),
    12: (41, 153, 158, 91, 61, 42, 142, 213, 97, 178, 100, 242),
    14: (156, 97, 192, 252, 95, 9, 157, 119, 138, 45, 18, 186, 83, 185),
    18: (83, 195, 100, 39, 188, 75, 66, 61, 241, 213, 109, 129, 94, 254, 225, 48, 90, 188),
    20: (15, 195, 244, 9, 233, 71, 168, 2, 188, 160, 153, 145, 253, 79, 108, 82, 27, 174, 186, 172),
    24: (
        52,
        190,
        88,
        205,
        109,
        39,
        176,
        21,
        155,
        197,
        251,
        223,
        155,
        21,
        5,
        172,
        254,
        124,
        12,
        181,
        184,
        96,
        50,
        193,
    ),
    28: (
        211,
        231,
        43,
        97,
        71,
        96,
        103,
        174,
        37,
        151,
        170,
        53,
        75,
        34,
        249,
        121,
        17,
        138,
        110,
        213,
        141,
        136,
        120,
        151,
        233,
        168,
        93,
        255,
    ),
}

# (data_cap, ec_cap, data_width, data_height) per ISO/IEC 16022 ECC 200 single-region squares
_DM_SIZES: tuple[tuple[int, int, int, int], ...] = (
    (8, 10, 12, 12),
    (12, 12, 14, 14),
    (18, 14, 16, 16),
    (22, 18, 18, 18),
    (30, 20, 20, 20),
    (36, 24, 22, 22),
    (44, 28, 24, 24),
)


def _dm_ecc(codewords: list[int], num_ec: int) -> list[int]:
    poly = _DM_FACTORS[num_ec]
    ecc = [0] * num_ec
    for cw in codewords:
        m = ecc[num_ec - 1] ^ cw
        for k in range(num_ec - 1, 0, -1):
            if m != 0 and poly[k] != 0:
                ecc[k] = ecc[k - 1] ^ _DM_ALOG[(_DM_LOG[m] + _DM_LOG[poly[k]]) % 255]
            else:
                ecc[k] = ecc[k - 1]
        if m != 0 and poly[0] != 0:
            ecc[0] = _DM_ALOG[(_DM_LOG[m] + _DM_LOG[poly[0]]) % 255]
        else:
            ecc[0] = 0
    return list(reversed(ecc))


def _dm_encode_ascii_codewords(payload: str) -> tuple[list[int], int, int]:
    encoded: list[int] = []
    i = 0
    while i < len(payload):
        if i + 1 < len(payload) and payload[i].isdigit() and payload[i + 1].isdigit():
            encoded.append(int(payload[i : i + 2]) + 130)
            i += 2
        else:
            o = ord(payload[i])
            if o > 127:
                raise ValueError("DataMatrix clean-room encoder expects ASCII payload")
            encoded.append(o + 1)
            i += 1

    chosen = next((spec for spec in _DM_SIZES if len(encoded) <= spec[0]), None)
    if chosen is None:
        raise ValueError(f"DataMatrix payload too long ({len(encoded)} codewords > 44)")

    data_cap, ec_cap, ncols, nrows = chosen
    if len(encoded) < data_cap:
        encoded.append(129)
    while len(encoded) < data_cap:
        pos = len(encoded) + 1
        pseudo = ((149 * pos) % 253) + 1
        val = 129 + pseudo
        encoded.append(val if val <= 254 else val - 254)
    return encoded + _dm_ecc(encoded, ec_cap), ncols, nrows


def _dm_place_corner_case(
    row: int,
    col: int,
    nrows: int,
    ncols: int,
    pos: int,
    place_mod: Callable[[int, int, int, int], None],
) -> int:
    corners: tuple[tuple[bool, tuple[tuple[int, int], ...]], ...] = (
        (
            row == nrows and col == 0,
            (
                (nrows - 1, 0),
                (nrows - 1, 1),
                (nrows - 1, 2),
                (0, ncols - 2),
                (0, ncols - 1),
                (1, ncols - 1),
                (2, ncols - 1),
                (3, ncols - 1),
            ),
        ),
        (
            row == nrows - 2 and col == 0 and (ncols % 4 != 0),
            (
                (nrows - 3, 0),
                (nrows - 2, 0),
                (nrows - 1, 0),
                (0, ncols - 4),
                (0, ncols - 3),
                (0, ncols - 2),
                (0, ncols - 1),
                (1, ncols - 1),
            ),
        ),
        (
            row == nrows - 2 and col == 0 and (ncols % 8 == 4),
            (
                (nrows - 3, 0),
                (nrows - 2, 0),
                (nrows - 1, 0),
                (0, ncols - 2),
                (0, ncols - 1),
                (1, ncols - 1),
                (2, ncols - 1),
                (3, ncols - 1),
            ),
        ),
        (
            row == nrows + 4 and col == 2 and (ncols % 8 == 0),
            (
                (nrows - 1, 0),
                (nrows - 1, ncols - 1),
                (0, ncols - 3),
                (0, ncols - 2),
                (0, ncols - 1),
                (1, ncols - 3),
                (1, ncols - 2),
                (1, ncols - 1),
            ),
        ),
    )
    for cond, coords in corners:
        if cond:
            for idx, (rr, cc) in enumerate(coords, start=1):
                place_mod(rr, cc, pos, idx)
            pos += 1
    return pos


def _dm_place_utah_bits(full_cw: list[int], ncols: int, nrows: int) -> list[int]:
    bits = [-1] * (ncols * nrows)

    def _module(r: int, c: int, pos: int, bit_idx: int) -> None:
        if r < 0:
            r += nrows
            c += 4 - ((nrows + 4) % 8)
        if c < 0:
            c += ncols
            r += 4 - ((ncols + 4) % 8)
        bits[r * ncols + c] = (full_cw[pos] >> (8 - bit_idx)) & 1

    def _utah(r: int, c: int, pos: int) -> None:
        offsets = ((-2, -2), (-2, -1), (-1, -2), (-1, -1), (-1, 0), (0, -2), (0, -1), (0, 0))
        for bit_idx, (dr, dc) in enumerate(offsets, start=1):
            _module(r + dr, c + dc, pos, bit_idx)

    pos = 0
    row, col = 4, 0
    while True:
        pos = _dm_place_corner_case(row, col, nrows, ncols, pos, _module)
        while True:
            if row < nrows and col >= 0 and bits[row * ncols + col] == -1:
                _utah(row, col, pos)
                pos += 1
            row -= 2
            col += 2
            if not (row >= 0 and col < ncols):
                break
        row += 1
        col += 3
        while True:
            if row >= 0 and col < ncols and bits[row * ncols + col] == -1:
                _utah(row, col, pos)
                pos += 1
            row += 2
            col -= 2
            if not (row < nrows and col >= 0):
                break
        row += 3
        col += 1
        if not (row < nrows or col < ncols):
            break

    if bits[(nrows - 1) * ncols + (ncols - 1)] == -1:
        bits[(nrows - 1) * ncols + (ncols - 1)] = 1
        bits[(nrows - 2) * ncols + (ncols - 2)] = 1
    return bits


def encode_datamatrix_svg(payload: str) -> str:
    full_cw, ncols, nrows = _dm_encode_ascii_codewords(payload)
    bits = _dm_place_utah_bits(full_cw, ncols, nrows)

    # Wrap with L-finder + clock border
    mat = [[0] * (ncols + 2) for _ in range(nrows + 2)]
    for c in range(ncols + 2):
        mat[0][c] = 1 if c % 2 == 0 else 0
        mat[nrows + 1][c] = 1
    for r in range(nrows + 2):
        mat[r][0] = 1
        mat[r][ncols + 1] = 1 if (nrows + 1 - r) % 2 == 0 else 0
    for r in range(nrows):
        for c in range(ncols):
            mat[r + 1][c + 1] = bits[r * ncols + c]

    return matrix_to_svg(mat, module_px=8.0, quiet_modules=4)


# ---------------------------------------------------------------------------
# PDF417 (ISO/IEC 15438, Byte compaction + ECC level 2)
# ---------------------------------------------------------------------------

_PDF417_EC2 = (237, 308, 436, 284, 646, 653, 428, 379)
_PDF417_START = 0x1FEA8
_PDF417_STOP = 0x3FA29


def _pdf417_high_level_byte(data: bytes) -> list[int]:
    """ISO/IEC 15438 byte compaction (latch 924 for 6-byte multiples, 901 otherwise)."""
    cws: list[int] = []
    n = len(data)
    if n >= 6 and n % 6 == 0:
        cws.append(924)
    else:
        cws.append(901)
    idx = 0
    while idx + 6 <= n:
        val = 0
        for j in range(6):
            val = val * 256 + data[idx + j]
        chunk = [0] * 5
        for j in range(4, -1, -1):
            chunk[j] = val % 900
            val //= 900
        cws.extend(chunk)
        idx += 6
    while idx < n:
        cws.append(data[idx])
        idx += 1
    return cws


def _pdf417_ec_level2(data_cws: list[int]) -> list[int]:
    k = 8
    e = [0] * k
    for cw in data_cws:
        t1 = (cw + e[k - 1]) % 929
        for j in range(k - 1, 0, -1):
            t2 = (t1 * _PDF417_EC2[j]) % 929
            e[j] = (e[j - 1] + 929 - t2) % 929
        t2 = (t1 * _PDF417_EC2[0]) % 929
        e[0] = (929 - t2) % 929
    return [(929 - x) % 929 for x in reversed(e)]


def _pdf417_pattern_runs(pattern: int, bit_len: int) -> list[tuple[bool, int]]:
    runs: list[tuple[bool, int]] = []
    cur = ((pattern >> (bit_len - 1)) & 1) == 1
    width = 0
    for shift in range(bit_len - 1, -1, -1):
        black = ((pattern >> shift) & 1) == 1
        if black == cur:
            width += 1
        else:
            runs.append((cur, width))
            cur = black
            width = 1
    runs.append((cur, width))
    return runs


def encode_pdf417_svg(payload: str, cols: int = 4) -> str:
    raw = payload.encode("utf-8")
    src = _pdf417_high_level_byte(raw)
    m = len(src)
    ec_level = 2
    k = 8
    rows = ((m + 1 + k) // cols) + 1
    if cols * rows >= (m + 1 + k + cols):
        rows -= 1
    rows = max(3, min(30, rows))
    pad = max(0, (cols * rows - k) - (m + 1))
    sym_len = m + pad + 1
    data_cws = [sym_len] + src + [900] * pad
    full_cws = data_cws + _pdf417_ec_level2(data_cws)

    svg_rows: list[list[tuple[bool, int]]] = []
    idx = 0
    for y in range(rows):
        cluster = y % 3
        if cluster == 0:
            left = 30 * (y // 3) + ((rows - 1) // 3)
            right = 30 * (y // 3) + (cols - 1)
        elif cluster == 1:
            left = 30 * (y // 3) + (ec_level * 3) + ((rows - 1) % 3)
            right = 30 * (y // 3) + ((rows - 1) // 3)
        else:
            left = 30 * (y // 3) + (cols - 1)
            right = 30 * (y // 3) + (ec_level * 3) + ((rows - 1) % 3)

        row_runs: list[tuple[bool, int]] = []
        row_runs.extend(_pdf417_pattern_runs(_PDF417_START, 17))
        row_runs.extend(_pdf417_pattern_runs(PDF417_CODEWORD_TABLE[cluster][left], 17))
        for _ in range(cols):
            cw = full_cws[idx]
            idx += 1
            row_runs.extend(_pdf417_pattern_runs(PDF417_CODEWORD_TABLE[cluster][cw], 17))
        row_runs.extend(_pdf417_pattern_runs(PDF417_CODEWORD_TABLE[cluster][right], 17))
        row_runs.extend(_pdf417_pattern_runs(_PDF417_STOP, 18))
        svg_rows.append(row_runs)

    return bars_to_svg(
        svg_rows,
        module_px=2.5,
        row_height_px=10.0,
        quiet_modules=10,
        caption=None,
    )
