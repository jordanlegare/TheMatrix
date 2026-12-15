#!/usr/bin/env python3
"""Validate checked-in Windows icon data before the native resource build."""
import struct
from pathlib import Path

assets = Path(__file__).resolve().parents[1] / "apps" / "desktop-qt" / "assets"
png = (assets / "thematrix-qt-panda.png").read_bytes()
ico = (assets / "thematrix-qt-panda.ico").read_bytes()
sizes = (16, 20, 24, 32, 40, 48, 64, 96, 128, 256)
signature = b"\x89PNG\r\n\x1a\n"


def check_png(data, size):
    assert data.startswith(signature) and data[12:16] == b"IHDR"
    assert struct.unpack_from(">II", data, 16) == (size, size)
    assert data[24:26] == b"\x08\x06", "Expected 8-bit RGBA PNG"


check_png(png, 256)
assert struct.unpack_from("<HHH", ico) == (0, 1, len(sizes))
offset = 6 + 16 * len(sizes)
for index, size in enumerate(sizes):
    w, h, colors, reserved, planes, bits, length, start = struct.unpack_from(
        "<BBBBHHII", ico, 6 + index * 16)
    assert (w or 256, h or 256, colors, reserved, planes, bits) == (size, size, 0, 0, 1, 32)
    assert start == offset and length > 0 and start + length <= len(ico)
    frame = ico[start:start + length]
    if size == 256:
        check_png(frame, size)
        assert frame == png, "Largest native icon and Qt PNG must match"
    else:
        assert struct.unpack_from("<IiiHHI", frame) == (40, size, size * 2, 1, 32, 0)
        # DWORD-aligned monochrome AND mask follows the bottom-up BGRA pixels.
        assert length == 40 + 4 * size * size + ((size + 31) // 32) * 4 * size
        alpha = frame[43:40 + 4 * size * size:4]
        assert 0 in alpha and 255 in alpha, "Icon must retain transparency and opaque pixels"
    offset += length
assert offset == len(ico)
print("PASS panda PNG and 10 native Windows ICO resolutions (16–256 px)")
