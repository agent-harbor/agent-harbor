#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Execute the real helper's noninteractive tray renderer and validate its PNG.

This supported diagnostic does not create a display, microphone, login item, or
daemon. It exercises the shipped executable and its linked runtime. Validate
every PNG chunk checksum and the complete image stream, not only file existence.
"""

from __future__ import annotations

from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import zlib


def verify_png(path: Path) -> None:
    data = path.read_bytes()
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        raise ValueError("tray gallery is not PNG")
    offset = 8
    image = bytearray()
    dimensions = None
    ended = False
    while offset < len(data):
        size = struct.unpack(">I", data[offset:offset + 4])[0]
        kind = data[offset + 4:offset + 8]
        content = data[offset + 8:offset + 8 + size]
        checksum = struct.unpack(">I", data[offset + 8 + size:offset + 12 + size])[0]
        if zlib.crc32(kind + content) != checksum:
            raise ValueError(f"invalid PNG checksum: {kind!r}")
        if kind == b"IHDR":
            dimensions = struct.unpack(">IIBBBBB", content)
        elif kind == b"IDAT":
            image.extend(content)
        elif kind == b"IEND":
            ended = True
        offset += size + 12
    # The gallery contains all eight activity states, both appearances, four
    # animation phases and three agent-count cases: 840x960 RGBA pixels.
    if dimensions != (840, 960, 8, 6, 0, 0, 0) or not ended or offset != len(data):
        raise ValueError(f"unexpected tray gallery PNG structure: {dimensions}")
    pixels = zlib.decompress(image)
    if len(pixels) != 960 * (840 * 4 + 1) or len(set(pixels)) < 16:
        raise ValueError("tray gallery image stream is incomplete or empty")


def main() -> None:
    with tempfile.TemporaryDirectory(prefix="background-tray-gallery-") as scratch:
        output = Path(scratch) / "gallery.png"
        subprocess.run([sys.argv[1], "--capture-tray-gallery", str(output)], check=True)
        verify_png(output)
    print("Background Process rendered a valid 840x960 RGBA tray gallery")


if __name__ == "__main__":
    main()
