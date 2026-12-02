#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Generate every Agent Harbor app-icon asset from the master.

    python3 -m scripts.app_icon.generate [--root DIR]

The master is `scripts/app_icon/master.json`, a colouring of the 12-dot mark
whose palette BSG-AREQ1 in specs/Brand-Style-Guide.md fixes. `ASSETS` lists
every file written and what consumes it. Nothing here is hand-edited: change
the master (and the spec), run this, commit the result.
`test_committed_icon_assets_match_master` fails when the two disagree.

File formats:
- .icns: Apple Icon Image format, written here directly (`write_icns`):
  one PNG block per representation, each rendered from the master at its
  exact size, so macOS never rescales one. Pillow's own ICNS writer omits
  the 16 and 32 px 1x blocks (icp4, icp5), which a 1x Dock and Finder read.
  It runs on any platform; iconutil is not needed.
  https://en.wikipedia.org/wiki/Apple_Icon_Image_format#Icon_types
- .ico: Windows icon with one PNG frame per size, each rendered exactly.
  https://pillow.readthedocs.io/en/stable/handbook/image-file-formats.html#ico
"""

from __future__ import annotations

import argparse
import io
import json
import struct
import sys
from dataclasses import dataclass
from pathlib import Path

from PIL import Image

from scripts.app_icon import icon as ai

HERE = Path(__file__).resolve().parent
MASTER = HERE / "master.json"
REPO_ROOT = HERE.parent.parent

# The .icns blocks: Apple's iconset sizes, 16, 32, 128, 256 and 512 pt at 1x
# and 2x, by OSType. Every block holds a PNG of the given pixel size.
ICNS_BLOCKS = (
    (b"icp4", 16),    # 16 pt @1x
    (b"ic11", 32),    # 16 pt @2x
    (b"icp5", 32),    # 32 pt @1x
    (b"ic12", 64),    # 32 pt @2x
    (b"ic07", 128),   # 128 pt @1x
    (b"ic13", 256),   # 128 pt @2x
    (b"ic08", 256),   # 256 pt @1x
    (b"ic14", 512),   # 256 pt @2x
    (b"ic09", 512),   # 512 pt @1x
    (b"ic10", 1024),  # 512 pt @2x
)
ICNS_SIZES = tuple(sorted({px for _, px in ICNS_BLOCKS}))
# electron-builder's Windows sizes (the app and the MSI).
ICO_SIZES = (16, 24, 32, 48, 64, 128, 256)
# Favicon sizes the shipped favicons carried, kept so no browser or OS
# surface loses the size it picked before.
FAVICON_SIZES = (16, 24, 32, 48, 64, 72, 96, 128, 256)
# electron-builder Linux icons (AppImage, deb, rpm, .desktop).
LINUX_SIZES = (16, 24, 32, 48, 64, 128, 256, 512, 1024)
# The web app manifest's icon sizes: Chrome's installability needs 192 and
# 512 (https://web.dev/articles/install-criteria).
PWA_SIZES = (192, 512)


@dataclass(frozen=True)
class Asset:
    path: str        # relative to the repository root
    kind: str        # svg | png | icns | ico
    sizes: tuple[int, ...] = ()
    full_bleed: bool = False  # tile fills the square (favicons)
    consumer: str = ""


ASSETS: tuple[Asset, ...] = (
    Asset("electron-app/assets/icon.svg", "svg",
          consumer="vector master shipped alongside the rasters"),
    Asset("electron-app/assets/icon.icns", "icns", ICNS_SIZES,
          consumer="electron-builder mac, nix/macos-app.nix, scripts/assemble-macos-app.py, "
                   "the background-app recipe (ah-background bundle)"),
    Asset("electron-app/assets/icon.ico", "ico", ICO_SIZES,
          consumer="electron-builder Windows: the app and the MSI (ARPPRODUCTICON)"),
    Asset("electron-app/assets/icon.png", "png", (512,), consumer="electron-builder"),
    *(Asset(f"electron-app/assets/icons/{n}x{n}.png", "png", (n,),
            consumer="electron-builder Linux") for n in LINUX_SIZES),
    Asset("assets/icon.png", "png", (1024,), consumer="repository-level copy"),
    Asset("assets/icon.icns", "icns", ICNS_SIZES, consumer="repository-level copy"),
    Asset("assets/icon.ico", "ico", ICO_SIZES, consumer="repository-level copy"),
    Asset("webui/app/src/assets/agent-harbor-icon.png", "png", (256,),
          consumer="WebUI asset"),
    *(Asset(p, "ico", FAVICON_SIZES, full_bleed=True, consumer="favicon")
      for p in ("assets/favicon.ico", "webui/app/public/favicon.ico",
                "apps/agent-harbor.com/app/favicon.ico",
                "apps/docs.agent-harbor.com/app/favicon.ico")),
    # The installable WebUI (specs/Phone-PWA.md § The Manifest). "any" icons
    # keep the tile's own shape; "maskable" ones fill the square, because the
    # launcher crops them to its own shape and a transparent margin would show
    # (https://www.w3.org/TR/appmanifest/#icon-masks). iOS rounds the Home
    # Screen icon itself, so the Apple touch icon fills the square too.
    *(Asset(f"webui/app/public/icons/icon-{n}.png", "png", (n,),
            consumer="web app manifest, purpose any") for n in PWA_SIZES),
    *(Asset(f"webui/app/public/icons/icon-maskable-{n}.png", "png", (n,), full_bleed=True,
            consumer="web app manifest, purpose maskable") for n in PWA_SIZES),
    Asset("webui/app/public/icons/apple-touch-icon.png", "png", (180,), full_bleed=True,
          consumer="iOS Home Screen icon (link rel=apple-touch-icon)"),
)


def load_master(path: Path = MASTER) -> ai.Colouring:
    data = {k: v for k, v in json.loads(path.read_text()).items() if not k.startswith("_")}
    return ai.Colouring.from_json(data)


def frame(c: ai.Colouring, asset: Asset, px: int) -> Image.Image:
    return ai.render_full_bleed(c, px) if asset.full_bleed else ai.render(c, px)


def png_bytes(img: Image.Image) -> bytes:
    buf = io.BytesIO()
    img.save(buf, format="PNG", optimize=True)
    return buf.getvalue()


def write_icns(out: Path, frames: dict[int, Image.Image]) -> None:
    """Write an .icns: the 'icns' magic and total length, then one block per
    representation (4-byte OSType, 4-byte big-endian length including the
    8-byte header, PNG data)."""
    blocks = b"".join(
        struct.pack(">4sI", ostype, 8 + len(data)) + data
        for ostype, data in ((t, png_bytes(frames[px])) for t, px in ICNS_BLOCKS)
    )
    out.write_bytes(struct.pack(">4sI", b"icns", 8 + len(blocks)) + blocks)


def read_icns(path: Path) -> list[tuple[bytes, Image.Image]]:
    """The (OSType, image) blocks of an .icns written by `write_icns`."""
    data = path.read_bytes()
    magic, total = struct.unpack(">4sI", data[:8])
    if magic != b"icns" or total != len(data):
        raise ValueError(f"{path}: not an icns file")
    blocks, off = [], 8
    while off < total:
        ostype, length = struct.unpack(">4sI", data[off:off + 8])
        if length < 8 or off + length > total:
            raise ValueError(f"{path}: truncated block {ostype!r}")
        blocks.append((ostype, Image.open(io.BytesIO(data[off + 8:off + length]))))
        off += length
    return blocks


def write_asset(c: ai.Colouring, asset: Asset, root: Path) -> Path:
    out = root / asset.path
    out.parent.mkdir(parents=True, exist_ok=True)
    if asset.kind == "svg":
        out.write_text(ai.icon_svg(c))
    elif asset.kind == "png":
        frame(c, asset, asset.sizes[0]).save(out, format="PNG", optimize=True)
    else:
        frames = [frame(c, asset, px) for px in asset.sizes]
        largest = frames[-1]
        if asset.kind == "icns":
            write_icns(out, dict(zip(asset.sizes, frames)))
        else:
            largest.save(out, format="ICO", sizes=[(px, px) for px in asset.sizes],
                         append_images=frames[:-1])
    return out


def generate(root: Path = REPO_ROOT, master: Path = MASTER) -> list[Path]:
    """Write every asset under `root`; return the paths written."""
    c = load_master(master)
    return [write_asset(c, asset, root) for asset in ASSETS]


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--root", type=Path, default=REPO_ROOT,
                    help="directory to write the assets under (default: the repository)")
    args = ap.parse_args(argv)
    for path in generate(args.root):
        print(path)
    return 0


if __name__ == "__main__":
    sys.exit(main())
