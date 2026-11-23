#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Refuse a Linux tarball whose `ah` is not a build of the given channel.

The release's portable and musl static tarballs
(scripts/package-portable-linux-tarballs.sh) each hold one top-level
directory with `bin/ah`. Release dry run 44977765846 published all three
(x86_64 portable, aarch64 portable, musl) with an `ah` that printed
"ah 0.6.17-dev (channel dev, checkout 084f50e9d704)"
(issues/2026-11-13-the-published-linux-portable-ah-reports-version-dev-and-channel-dev-instead-of-the-release-version-and-channel.org).
For each tarball this extracts `<top>/bin/ah`, runs `--version` and requires
it to exit 0 and name `channel <channel>`, the rule
scripts/check_nfpm_packages.py applies to the nFPM packages' `ah`
(specs/Local-State-Channels.md § Build channels). The binary must run on
this host, so each release job checks only the tarballs of its own
architecture.

Usage: check_tarball_ah_channel.py --channel release|dev <tarball>...

Exit 0 when every tarball passes, 1 when any is refused (each problem on
stderr), 2 on bad usage.
"""

from __future__ import annotations

import argparse
import re
import sys
import tarfile
from pathlib import Path

# Run as `python3 -I`, which does not put this directory on sys.path.
sys.path.insert(0, str(Path(__file__).resolve().parent))
from check_nfpm_packages import ah_channel_problems  # noqa: E402

AH_MEMBER = re.compile(r"^(?:\./)?[^/]+/bin/ah$")


def tarball_problems(tarball: Path, channel: str) -> list[str]:
    """The problems with `tarball`'s `ah`; empty when it reports `channel`."""
    try:
        with tarfile.open(tarball, "r:*") as archive:
            members = [entry for entry in archive.getmembers() if AH_MEMBER.match(entry.name) and entry.isfile()]
            if len(members) != 1:
                return [f"{tarball.name}: expected one <top>/bin/ah, found {[entry.name for entry in members]}"]
            extracted = archive.extractfile(members[0])
            assert extracted is not None  # a regular file always has data
            ah = extracted.read()
    except (OSError, tarfile.TarError) as error:
        return [f"{tarball.name}: cannot read: {error}"]
    return ah_channel_problems(ah, f"{tarball.name}: {members[0].name}", channel)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--channel", choices=("dev", "release"), required=True,
                        help="the build channel every tarball's ah must report")
    parser.add_argument("tarballs", type=Path, nargs="+", help="the tarballs to check")
    arguments = parser.parse_args(argv)
    problems = [problem for tarball in arguments.tarballs for problem in tarball_problems(tarball, arguments.channel)]
    for problem in problems:
        print(f"tarball ah channel check: {problem}", file=sys.stderr)
    if problems:
        return 1
    print(f"ah reports channel {arguments.channel} in: "
          + ", ".join(tarball.name for tarball in arguments.tarballs))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
