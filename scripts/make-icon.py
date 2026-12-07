#!/usr/bin/env python3
"""Draw gideon's app icon: an open book on a dark e-ink-style tile.

Usage: make-icon.py <out.png>

Writes a 1024x1024 RGBA PNG with only the standard library, so the macOS
packaging (scripts/package-macos.sh) needs no image tools beyond sips and
iconutil and the repo holds no binary icon. The web app's favicon is an
emoji, which can't be rendered reliably at build time, hence this drawing.
"""

import struct
import sys
import zlib

SIZE = 1024
TILE_MARGIN = 100  # macOS icon grid: the tile is 824 of 1024 px
TILE_RADIUS = 185
INK = (34, 37, 43, 255)
PAPER = (244, 241, 232, 255)
LINE = (150, 146, 138, 255)
CLEAR = (0, 0, 0, 0)


def inside_rounded(x, y, x0, y0, x1, y1, r):
    if not (x0 <= x < x1 and y0 <= y < y1):
        return False
    cx = min(max(x, x0 + r), x1 - 1 - r)
    cy = min(max(y, y0 + r), y1 - 1 - r)
    return (x - cx) ** 2 + (y - cy) ** 2 <= r * r


def pixel(x, y):
    t0, t1 = TILE_MARGIN, SIZE - TILE_MARGIN
    if not inside_rounded(x, y, t0, t0, t1, t1, TILE_RADIUS):
        return CLEAR
    # Two pages either side of a spine at the centre; the outer edges dip a
    # little lower than the spine, like an open book seen from above.
    spine, gap = SIZE // 2, 14
    top, bottom = 290, 735
    for left, right in ((235, spine - gap), (spine + gap, SIZE - 235)):
        if left <= x < right:
            # Distance from the spine, 0..1: page tops curve down outwards.
            d = abs(x - spine) / (spine - 235)
            sag = int(38 * d * d)
            if top + sag <= y < bottom + sag // 2:
                # Text lines.
                row = y - (top + sag) - 70
                margin_ok = left + 48 <= x < right - 48
                if margin_ok and row >= 0 and row % 56 < 16 and row < 330:
                    return LINE
                return PAPER
    return INK


def png(width, height, rows):
    def chunk(tag, data):
        body = tag + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body) & 0xFFFFFFFF)

    raw = b"".join(b"\x00" + row for row in rows)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(raw, 9))
        + chunk(b"IEND", b"")
    )


def main():
    rows = []
    for y in range(SIZE):
        row = bytearray()
        for x in range(SIZE):
            row.extend(pixel(x, y))
        rows.append(bytes(row))
    with open(sys.argv[1], "wb") as f:
        f.write(png(SIZE, SIZE, rows))


if __name__ == "__main__":
    main()
