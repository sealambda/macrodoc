#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Read-only LAN model-pack HTTP server and UTF-8 terminal QR pairing helper."""

from __future__ import annotations

import argparse
import functools
import http.server
import io
import ipaddress
import os
import socket
import subprocess
import sys
import urllib.parse
from collections.abc import Callable, Sequence
from pathlib import Path

# ISO/IEC 18004 QR Code (Byte mode, EC Level L, Versions 1..10)
# Table tuples: (total_codewords, ec_codewords_per_block, num_blocks_g1, data_cw_g1, num_blocks_g2, data_cw_g2)
_QR_VER_L = {
    1: (26, 7, 1, 19, 0, 0),
    2: (44, 10, 1, 34, 0, 0),
    3: (70, 15, 1, 55, 0, 0),
    4: (100, 20, 1, 80, 0, 0),
    5: (134, 26, 1, 108, 0, 0),
    6: (172, 18, 2, 68, 0, 0),
    7: (196, 20, 2, 78, 0, 0),
    8: (242, 24, 2, 97, 0, 0),
    9: (292, 30, 2, 116, 0, 0),
    10: (346, 18, 2, 68, 2, 69),
}

_ALIGN_POS = {
    1: [],
    2: [6, 18],
    3: [6, 22],
    4: [6, 26],
    5: [6, 30],
    6: [6, 34],
    7: [6, 22, 38],
    8: [6, 24, 42],
    9: [6, 26, 46],
    10: [6, 28, 50],
}


def _gf_init() -> tuple[list[int], list[int]]:
    exp = [0] * 512
    log = [0] * 256
    x = 1
    for i in range(255):
        exp[i] = x
        log[x] = i
        x <<= 1
        if x & 0x100:
            x ^= 0x11D
    for i in range(255, 512):
        exp[i] = exp[i - 255]
    return exp, log


_GF_EXP, _GF_LOG = _gf_init()


def _gf_mul(a: int, b: int) -> int:
    if a == 0 or b == 0:
        return 0
    return _GF_EXP[_GF_LOG[a] + _GF_LOG[b]]


def _rs_gen_poly(degree: int) -> list[int]:
    poly = [1]
    for i in range(degree):
        factor = [1, _GF_EXP[i]]
        res = [0] * (len(poly) + 1)
        for j, pj in enumerate(poly):
            for k, fk in enumerate(factor):
                res[j + k] ^= _gf_mul(pj, fk)
        poly = res
    return poly


def _rs_remainder(data: list[int], ec_len: int) -> list[int]:
    gen = _rs_gen_poly(ec_len)
    buf = list(data) + [0] * ec_len
    for i in range(len(data)):
        coef = buf[i]
        if coef != 0:
            for j in range(1, len(gen)):
                buf[i + j] ^= _gf_mul(gen[j], coef)
    return buf[len(data) :]


_QR_MASK_CONDS: tuple[Callable[[int, int], bool], ...] = (
    lambda r, c: (r + c) % 2 == 0,
    lambda r, _c: r % 2 == 0,
    lambda _r, c: c % 3 == 0,
    lambda r, c: (r + c) % 3 == 0,
    lambda r, c: ((r // 2) + (c // 3)) % 2 == 0,
    lambda r, c: ((r * c) % 2) + ((r * c) % 3) == 0,
    lambda r, c: (((r * c) % 2) + ((r * c) % 3)) % 2 == 0,
    lambda r, c: (((r + c) % 2) + ((r * c) % 3)) % 2 == 0,
)

_QR_REM_BITS = {1: 0, 2: 7, 3: 7, 4: 7, 5: 7, 6: 7, 7: 0, 8: 0, 9: 0, 10: 0}


def _select_qr_version(raw: bytes) -> int:
    for v in range(1, 11):
        _, _, n1, d1, n2, d2 = _QR_VER_L[v]
        total_data_cw = n1 * d1 + n2 * d2
        cc_bits = 8 if v <= 9 else 16
        cap_bytes = (total_data_cw * 8 - 4 - cc_bits) // 8
        if len(raw) <= cap_bytes:
            return v
    raise ValueError(f"QR payload too long ({len(raw)} bytes)")


def _build_qr_bitstream(raw: bytes, version: int) -> list[int]:
    _, ec_cw, n1, d1, n2, d2 = _QR_VER_L[version]
    total_data_cw = n1 * d1 + n2 * d2
    cc_bits = 8 if version <= 9 else 16

    bits: list[int] = []

    def push_bits(val: int, width: int) -> None:
        bits.extend((val >> shift) & 1 for shift in range(width - 1, -1, -1))

    push_bits(0b0100, 4)  # Byte mode
    push_bits(len(raw), cc_bits)
    for b in raw:
        push_bits(b, 8)
    rem = total_data_cw * 8 - len(bits)
    push_bits(0, min(4, rem))
    while len(bits) % 8 != 0:
        bits.append(0)
    data_cws = [sum(bits[i + k] << (7 - k) for k in range(8)) for i in range(0, len(bits), 8)]
    pad_bytes = (0xEC, 0x11)
    idx = 0
    while len(data_cws) < total_data_cw:
        data_cws.append(pad_bytes[idx % 2])
        idx += 1

    blocks: list[list[int]] = []
    ec_blocks: list[list[int]] = []
    pos = 0
    for count, dlen in ((n1, d1), (n2, d2)):
        for _ in range(count):
            blk = data_cws[pos : pos + dlen]
            pos += dlen
            blocks.append(blk)
            ec_blocks.append(_rs_remainder(blk, ec_cw))

    codewords = [blk[i] for i in range(max(d1, d2)) for blk in blocks if i < len(blk)]
    codewords.extend(eblk[i] for i in range(ec_cw) for eblk in ec_blocks)

    bitstream = [(cw >> shift) & 1 for cw in codewords for shift in range(7, -1, -1)]
    bitstream.extend([0] * _QR_REM_BITS[version])
    return bitstream


def _place_qr_version_info(
    size: int,
    version: int,
    set_func: Callable[[int, int, bool], None],
) -> None:
    if version < 7:
        return
    vbits = version << 12
    rem_v = vbits
    for i in range(17, 11, -1):
        if (rem_v >> i) & 1:
            rem_v ^= 0x1F25 << (i - 12)
    vword = vbits | rem_v
    for i in range(18):
        bit = bool((vword >> i) & 1)
        r = i // 3
        c = size - 11 + (i % 3)
        set_func(r, c, bit)
        set_func(c, r, bit)


def _place_qr_finder(
    size: int,
    r0: int,
    c0: int,
    set_func: Callable[[int, int, bool], None],
) -> None:
    for dr in range(-1, 8):
        for dc in range(-1, 8):
            r, c = r0 + dr, c0 + dc
            if 0 <= r < size and 0 <= c < size:
                in_outer = 0 <= dr <= 6 and 0 <= dc <= 6
                on_border = dr in (0, 6) or dc in (0, 6)
                in_inner = 2 <= dr <= 4 and 2 <= dc <= 4
                set_func(r, c, in_outer and (on_border or in_inner))


def _place_qr_function_patterns(
    size: int,
    version: int,
) -> tuple[list[list[bool | None]], list[list[bool]]]:
    modules: list[list[bool | None]] = [[None] * size for _ in range(size)]
    is_func = [[False] * size for _ in range(size)]

    def set_func(r: int, c: int, val: bool) -> None:
        modules[r][c] = val
        is_func[r][c] = True

    for r0, c0 in ((0, 0), (0, size - 7), (size - 7, 0)):
        _place_qr_finder(size, r0, c0, set_func)

    for i in range(8, size - 8):
        val = (i % 2) == 0
        set_func(6, i, val)
        set_func(i, 6, val)

    for r in _ALIGN_POS[version]:
        for c in _ALIGN_POS[version]:
            if is_func[r][c]:
                continue
            for dr in range(-2, 3):
                for dc in range(-2, 3):
                    set_func(r + dr, c + dc, max(abs(dr), abs(dc)) in (0, 2))

    # Reserve format info + dark module
    for i in range(9):
        if i != 6:
            set_func(8, i, False)
            set_func(i, 8, False)
    for i in range(8):
        set_func(8, size - 1 - i, False)
        set_func(size - 1 - i, 8, False)
    set_func(size - 8, 8, True)
    _place_qr_version_info(size, version, set_func)
    return modules, is_func


def _place_qr_data_bits(
    size: int,
    bitstream: Sequence[int],
    modules: list[list[bool | None]],
    is_func: list[list[bool]],
) -> None:
    bidx = 0
    up = True
    col = size - 1
    while col > 0:
        if col == 6:
            col -= 1
        rows = range(size - 1, -1, -1) if up else range(size)
        for row in rows:
            for dc in (0, -1):
                c = col + dc
                if not is_func[row][c]:
                    modules[row][c] = bool(bitstream[bidx]) if bidx < len(bitstream) else False
                    bidx += 1
        up = not up
        col -= 2


def _apply_qr_format(grid: list[list[bool]], mask: int) -> None:
    size = len(grid)
    data = (0b01 << 3) | mask  # EC Level L = 01
    rem_f = data << 10
    for i in range(14, 9, -1):
        if (rem_f >> i) & 1:
            rem_f ^= 0x537 << (i - 10)
    fmt = ((data << 10) | rem_f) ^ 0x5412
    for i in range(15):
        bit = bool((fmt >> i) & 1)
        if i >= 9:
            grid[8][14 - i] = bit
        elif i == 8:
            grid[8][7] = bit
        elif i == 7:
            grid[8][8] = bit
        elif i == 6:
            grid[7][8] = bit
        else:
            grid[i][8] = bit
        if i >= 8:
            grid[size - 15 + i][8] = bit
        else:
            grid[8][size - 1 - i] = bit


def _qr_line_run_penalty(line: Sequence[bool]) -> int:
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


def _qr_penalty(grid: list[list[bool]]) -> int:
    size = len(grid)
    score = sum(_qr_line_run_penalty(row) for row in grid)
    score += sum(_qr_line_run_penalty([grid[r][c] for r in range(size)]) for c in range(size))
    for r in range(size - 1):
        for c in range(size - 1):
            v = grid[r][c]
            if v == grid[r][c + 1] == grid[r + 1][c] == grid[r + 1][c + 1]:
                score += 3
    dark = sum(1 for row in grid for cell in row if cell)
    pct = (dark * 100) // (size * size)
    score += min(abs(pct - 50) // 5, 10) * 10
    return score


def _encode_qr_matrix(payload: str) -> list[list[bool]]:
    raw = payload.encode("utf-8")
    version = _select_qr_version(raw)
    bitstream = _build_qr_bitstream(raw, version)
    size = 17 + 4 * version
    modules, is_func = _place_qr_function_patterns(size, version)
    _place_qr_data_bits(size, bitstream, modules, is_func)

    best_grid: list[list[bool]] | None = None
    best_score = 1 << 60
    for mask_idx, mask_fn in enumerate(_QR_MASK_CONDS):
        cand = [
            [bool(modules[r][c]) ^ (not is_func[r][c] and mask_fn(r, c)) for c in range(size)]
            for r in range(size)
        ]
        _apply_qr_format(cand, mask_idx)
        sc = _qr_penalty(cand)
        if sc < best_score:
            best_score = sc
            best_grid = cand
    if best_grid is None:
        raise RuntimeError("QR mask evaluation failed to produce a grid")
    return best_grid


def render_qr_utf8(payload: str, border: int = 2) -> str:
    grid = _encode_qr_matrix(payload)
    n = len(grid)
    padded: list[list[bool]] = [[False] * (n + 2 * border) for _ in range(n + 2 * border)]
    for r in range(n):
        for c in range(n):
            padded[r + border][c + border] = grid[r][c]

    lines: list[str] = []
    h = len(padded)
    w = len(padded[0])
    for r in range(0, h, 2):
        row_chars: list[str] = []
        top_row = padded[r]
        bot_row = padded[r + 1] if r + 1 < h else [False] * w
        for c in range(w):
            t = top_row[c]
            b = bot_row[c]
            if t and b:
                row_chars.append("█")
            elif t and not b:
                row_chars.append("▀")
            elif not t and b:
                row_chars.append("▄")
            else:
                row_chars.append(" ")
        lines.append("".join(row_chars))
    return "\n".join(lines)


def _is_rfc1918_ipv4(ip_str: str) -> bool:
    try:
        addr = ipaddress.IPv4Address(ip_str)
    except ipaddress.AddressValueError:
        return False
    return addr.is_private and not addr.is_loopback and not addr.is_link_local


def _is_routable_lan_ipv4(ip_str: str) -> bool:
    try:
        addr = ipaddress.IPv4Address(ip_str)
    except ipaddress.AddressValueError:
        return False
    return not (addr.is_loopback or addr.is_link_local or addr.is_unspecified or addr.is_multicast)


def detect_lan_ip() -> str:
    fallback = ""
    if sys.platform == "darwin":
        for iface in ("en0", "en1", "en2"):
            res = subprocess.run(
                ["ipconfig", "getifaddr", iface],
                capture_output=True,
                text=True,
                check=False,
            )
            ip = res.stdout.strip()
            if res.returncode == 0 and ip:
                if _is_rfc1918_ipv4(ip):
                    return ip
                if not fallback and _is_routable_lan_ipv4(ip):
                    fallback = ip
    try:
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
            s.connect(("192.0.2.1", 80))
            ip = s.getsockname()[0]
            if ip:
                if _is_rfc1918_ipv4(ip):
                    return ip
                if not fallback and _is_routable_lan_ipv4(ip):
                    fallback = ip
    except OSError:
        pass
    return fallback or "127.0.0.1"


def read_minisign_pubkey_b64(pubkey_path: Path) -> str:
    if not pubkey_path.is_file():
        return ""
    for line in pubkey_path.read_text(encoding="utf-8").splitlines():
        stripped = line.strip()
        if stripped and not stripped.startswith("untrusted comment:"):
            return stripped
    return ""


class ReadOnlyPacksHandler(http.server.SimpleHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    @property
    def packs_dir(self) -> Path:
        return Path(getattr(self, "directory", "."))

    def _validate_request_path(self, url_path: str) -> tuple[bool, Path | None]:
        raw_path = urllib.parse.urlsplit(url_path).path
        unquoted = urllib.parse.unquote(raw_path)
        if "\\" in unquoted or "\x00" in unquoted:
            return False, None
        parts = [p for p in unquoted.split("/") if p]
        for part in parts:
            if part.startswith("."):
                return False, None
        base_resolved = self.packs_dir.resolve()
        cur = base_resolved
        for part in parts:
            cur = cur / part
            if cur.is_symlink():
                return False, None
        try:
            resolved = cur.resolve()
        except OSError:
            return False, None
        if not resolved.is_relative_to(base_resolved):
            return False, None
        return True, cur

    def translate_path(self, path: str) -> str:
        ok, target = self._validate_request_path(path)
        if not ok or target is None:
            return str(self.packs_dir.resolve() / ".__macrodoc_forbidden__")
        return str(target)

    def list_directory(self, path: str | os.PathLike[str]) -> io.BytesIO | None:
        self.send_error(403, "Directory listing forbidden")
        return None

    def do_POST(self) -> None:
        self.send_error(405, "Method Not Allowed (read-only pack server)")

    def do_PUT(self) -> None:
        self.send_error(405, "Method Not Allowed (read-only pack server)")

    def do_DELETE(self) -> None:
        self.send_error(405, "Method Not Allowed (read-only pack server)")

    def do_HEAD(self) -> None:
        if urllib.parse.urlsplit(self.path).path == "/healthz":
            body = b"ok\n"
            self.send_response(200)
            self.send_header("Content-Type", "text/plain; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            return
        ok, target = self._validate_request_path(self.path)
        if not ok or target is None or target.is_dir():
            self.send_error(403, "Forbidden")
            return
        super().do_HEAD()

    def do_GET(self) -> None:
        if urllib.parse.urlsplit(self.path).path == "/healthz":
            body = b"ok\n"
            self.send_response(200)
            self.send_header("Content-Type", "text/plain; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        ok, target = self._validate_request_path(self.path)
        if not ok or target is None or target.is_dir():
            self.send_error(403, "Forbidden")
            return
        super().do_GET()


def main() -> int:
    parser = argparse.ArgumentParser(description="Macrodoc read-only LAN pack server & QR helper")
    sub = parser.add_subparsers(dest="cmd", required=True)

    srv = sub.add_parser("serve", help="Run read-only HTTP server over packs directory")
    srv.add_argument("--host", default="127.0.0.1")
    srv.add_argument("--port", type=int, default=18765)
    srv.add_argument("--packs-dir", type=Path, required=True)

    qr = sub.add_parser("pairing-info", help="Print pairing URI and UTF-8 terminal QR code")
    qr.add_argument("--port", type=int, default=18765)
    qr.add_argument("--pubkey-file", type=Path, required=True)
    qr.add_argument("--host-override", default="")

    args = parser.parse_args()
    if args.cmd == "serve":
        packs_dir = args.packs_dir.resolve()
        packs_dir.mkdir(parents=True, exist_ok=True)
        handler = functools.partial(ReadOnlyPacksHandler, directory=str(packs_dir))
        http.server.ThreadingHTTPServer.allow_reuse_address = True
        server = http.server.ThreadingHTTPServer((args.host, args.port), handler)
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass
        finally:
            server.server_close()
        return 0

    host = args.host_override.strip() or detect_lan_ip()
    pub_b64 = read_minisign_pubkey_b64(args.pubkey_file)
    pub_q = urllib.parse.quote(pub_b64, safe="")
    uri = f"macrodoc-packs://http://{host}:{args.port}/catalog.json?pubkey={pub_q}"
    print(f"LAN Pack Catalog: http://{host}:{args.port}/catalog.json")
    print(f"Pairing URI:      {uri}")
    if pub_b64:
        print(f"Minisign Pubkey:  {pub_b64}")
    else:
        print("Minisign Pubkey:  <not yet generated; run m-models pack>")
    print("")
    print(render_qr_utf8(uri))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
