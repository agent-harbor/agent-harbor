#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The Nix-bundler .deb and .rpm put the bundled CLIs on PATH, `oq` included.

scripts/bundle-linux-package.sh builds the self-contained packages with
`nix bundle --bundler .#toDEB` / `.#toRPM`, which link only the package's
mainProgram (`ah`), then repacks each package to link every further CLI
beside it: the .deb with dpkg-deb, the .rpm with rpm2cpio, cpio and fpm.
`oq` is one of them: every native Linux package puts the bundled Org query CLI
on PATH (operator decisions 2026-11-17 and 2026-11-19, specs/Packaging.md
§ Package Components).

These cases run the real script on real packages and read the repacked
packages back with dpkg-deb and rpm.

Mock justification: `nix` is a stand-in on PATH that writes the package a
`nix bundle` would, because the real bundle embeds the whole closure of `ah`
(about 77 MB) and needs a full Nix build. It builds it the way the bundler
does (nix-utils' buildFakeSingleDeb/RPM: `fpm -s dir` over the `nix` store
tree and a `bin` directory holding the mainProgram link), from a small
synthetic store tree whose binaries are one-line files under a fake store
path. The post-processing under test reads only the package's file tree,
which the stand-in reproduces.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import tempfile
import textwrap
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/bundle-linux-package.sh"
STORE = "/nix/store/00000000000000000000000000000000-agent-harbor"
EXTRA_CLIS = ("ah-fs-snapshots-daemon", "oq", "codex", "codex-acp", "claude-code-acp")
FORMATS = ("deb", "rpm")

# The stand-in `nix`: `nix bundle --bundler .#toDEB|.#toRPM .#<pkg> -o <out>`
# runs fpm over $FAKE_BUNDLE_TREE as the bundler does, into a directory
# standing in for the bundle's store path, and makes <out> a symlink to it, as
# `nix -o` does. Anything else is refused, so the test notices if the script
# starts calling `nix` differently.
FAKE_NIX = textwrap.dedent("""\
    #!/usr/bin/env bash
    set -euo pipefail
    case "$1 $2 $3" in
      "bundle --bundler .#toDEB") format=deb ;;
      "bundle --bundler .#toRPM") format=rpm ;;
      *) echo "fake nix: unexpected: $*" >&2; exit 2 ;;
    esac
    [[ "$5" == "-o" ]] || { echo "fake nix: unexpected: $*" >&2; exit 2; }
    pkg="${4#.#}"
    store="$FAKE_STORE/bundle-$pkg-$format"
    mkdir -p "$store"
    (cd "$FAKE_BUNDLE_TREE" && fpm -s dir -t "$format" --name "$pkg" -v 0.6.17 \\
      --package "$store/" nix bin >/dev/null)
    ln -s "$store" "$6"
    """)


def bundle_tree(root: Path, binaries: tuple[str, ...]) -> Path:
    """The tree the bundler packages: the store path and its /bin/ah link."""
    tree = root / "tree"
    bin_dir = tree / STORE.lstrip("/") / "bin"
    bin_dir.mkdir(parents=True)
    for name in ("ah", *binaries):
        (bin_dir / name).write_text(f"#!/bin/sh\necho {name}\n")
        (bin_dir / name).chmod(0o755)
    (tree / "bin").mkdir()
    (tree / "bin/ah").symlink_to(f"{STORE}/bin/ah")
    return tree


def bin_links(package: Path) -> dict[str, str]:
    """The entries of a package's /bin, each with its link target."""
    links = {}
    if package.suffix == ".deb":
        listing = subprocess.run(["dpkg-deb", "-c", str(package)], capture_output=True, text=True,
                                 check=True).stdout
        for line in listing.splitlines():
            # `lrwxrwxrwx root/root 0 <date> <time> ./bin/oq -> /nix/store/...`
            path, _, target = line.split(None, 5)[5].partition(" -> ")
            if path.startswith("./bin/") and not path.endswith("/"):
                links[path.removeprefix("./bin/")] = target
    else:
        listing = subprocess.run(["rpm", "-qp", "--queryformat", "[%{FILENAMES}\t%{FILELINKTOS}\n]",
                                  str(package)], capture_output=True, text=True, check=True).stdout
        for line in listing.splitlines():
            path, _, target = line.partition("\t")
            if path.startswith("/bin/"):
                links[path.removeprefix("/bin/")] = target
    return links


class BundleTest(unittest.TestCase):
    def setUp(self) -> None:
        for tool in ("dpkg-deb", "rpm", "rpm2cpio", "cpio", "fpm"):
            if not shutil.which(tool):
                raise AssertionError(f"{tool} is not on PATH: run inside the dev shell")
        self.work = Path(tempfile.mkdtemp(prefix="bundle-linux-package-"))
        self.addCleanup(shutil.rmtree, self.work, True)
        fake_bin = self.work / "fake-bin"
        fake_bin.mkdir()
        (fake_bin / "nix").write_text(FAKE_NIX)
        (fake_bin / "nix").chmod(0o755)
        self.path = f"{fake_bin}{os.pathsep}{os.environ['PATH']}"

    def bundle(self, package_format: str, binaries: tuple[str, ...]) -> tuple[Path, str]:
        work = self.work / package_format
        work.mkdir(exist_ok=True)
        tree = bundle_tree(work / "fixture", binaries)
        result = subprocess.run(
            ["bash", str(SCRIPT), package_format, "agent-harbor", "out"], cwd=work, capture_output=True,
            text=True, env={**os.environ, "PATH": self.path, "FAKE_BUNDLE_TREE": str(tree),
                            "FAKE_STORE": str(work / "store"), "TMPDIR": str(work)})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        (package,) = (work / "out").glob(f"*.{package_format}")
        return package, result.stdout

    def test_every_bundled_cli_is_linked_into_bin(self) -> None:
        for package_format in FORMATS:
            with self.subTest(format=package_format):
                package, _ = self.bundle(package_format, EXTRA_CLIS)
                self.assertEqual(bin_links(package),
                                 {name: f"{STORE}/bin/{name}" for name in ("ah", *EXTRA_CLIS)})

    def test_the_repacked_rpm_keeps_its_name_version_and_files(self) -> None:
        package, _ = self.bundle("rpm", EXTRA_CLIS)
        query = subprocess.run(["rpm", "-qp", "--queryformat", "%{NAME} %{VERSION} %{RELEASE}", str(package)],
                               capture_output=True, text=True, check=True).stdout
        self.assertEqual(query, "agent-harbor 0.6.17 1")
        files = subprocess.run(["rpm", "-qpl", str(package)], capture_output=True, text=True,
                               check=True).stdout.splitlines()
        self.assertIn(f"{STORE}/bin/oq", files)

    def test_a_cli_missing_from_the_bundle_gets_no_link(self) -> None:
        # Negative control: with no `oq` in the store tree the script skips it
        # with a warning, and the reader finds no /bin/oq.
        for package_format in FORMATS:
            with self.subTest(format=package_format):
                package, output = self.bundle(package_format,
                                              tuple(name for name in EXTRA_CLIS if name != "oq"))
                links = bin_links(package)
                self.assertNotIn("oq", links)
                self.assertIn("ah-fs-snapshots-daemon", links)
                self.assertIn(f"Warning: {STORE}/bin/oq not found in package, skipping", output)


if __name__ == "__main__":
    unittest.main()
