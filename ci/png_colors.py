#!/usr/bin/env python3
"""Count the distinct pixel values in a PNG and fail if there are too few.

    python3 ci/png_colors.py first-frame.png [--min 2]

The desktop smoke test renders the first frame headlessly. A frame of one
colour (all white, all black) still has the right size, so checking the
dimensions alone passes a blank render; this catches it. Standard library
only (zlib + struct): 8-bit grayscale, RGB, RGBA and gray+alpha,
non-interlaced — what the `image` crate writes.
"""

import argparse
import struct
import sys
import zlib

CHANNELS = {0: 1, 2: 3, 4: 2, 6: 4}


def chunks(data):
    pos = 8
    while pos < len(data):
        (length,) = struct.unpack(">I", data[pos : pos + 4])
        kind = data[pos + 4 : pos + 8]
        yield kind, data[pos + 8 : pos + 8 + length]
        pos += 12 + length


def paeth(a, b, c):
    p = a + b - c
    pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    return b if pb <= pc else c


def pixels(path):
    data = open(path, "rb").read()
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        sys.exit(f"{path}: not a PNG")
    idat = b""
    for kind, body in chunks(data):
        if kind == b"IHDR":
            width, height, depth, colour, _, _, interlace = struct.unpack(">IIBBBBB", body)
        elif kind == b"IDAT":
            idat += body
    if depth != 8 or colour not in CHANNELS or interlace:
        sys.exit(f"{path}: unsupported PNG (depth {depth}, colour {colour}, interlace {interlace})")
    bpp = CHANNELS[colour]
    stride = width * bpp
    raw = zlib.decompress(idat)
    prev = bytearray(stride)
    pos = 0
    for _ in range(height):
        ftype = raw[pos]
        line = bytearray(raw[pos + 1 : pos + 1 + stride])
        pos += 1 + stride
        for i in range(stride):
            a = line[i - bpp] if i >= bpp else 0
            b = prev[i]
            c = prev[i - bpp] if i >= bpp else 0
            if ftype == 1:
                line[i] = (line[i] + a) & 0xFF
            elif ftype == 2:
                line[i] = (line[i] + b) & 0xFF
            elif ftype == 3:
                line[i] = (line[i] + (a + b) // 2) & 0xFF
            elif ftype == 4:
                line[i] = (line[i] + paeth(a, b, c)) & 0xFF
        for i in range(0, stride, bpp):
            yield bytes(line[i : i + bpp])
        prev = line


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("png")
    parser.add_argument("--min", type=int, default=2, help="fewest distinct values to accept")
    args = parser.parse_args()
    distinct = set(pixels(args.png))
    print(f"{args.png}: {len(distinct)} distinct pixel values")
    if len(distinct) < args.min:
        sys.exit(f"{args.png}: expected at least {args.min} distinct pixel values — a blank frame?")


if __name__ == "__main__":
    main()
