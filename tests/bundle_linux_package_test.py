#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The Nix-bundler agent-harbor-fs .deb and .rpm link the same executables.

scripts/bundle-linux-package.sh builds the self-contained agent-harbor-fs
packages with `nix bundle --bundler .#toDEB` / `.#toRPM`, which link only the
package's mainProgram (`agentharborfs-fuse`), then repacks each package to
link its other executable (`agentharborfs-daemon`) beside it: the .deb with
dpkg-deb, the .rpm with rpm2cpio, cpio and fpm. agent-harbor-fs is the only
package the release bundles; the script refuses the whole `agent-harbor`
package, whose bundles were too large to publish (BPP-M2n, operator decision
2026-11-18, specs/Packaging.md "1. Nix Bundler Packages"). The native packages
put `oq` on PATH through the lightweight nFPM packages instead
(tests/nfpm_oq_conflict_test.py).

These cases run the real script on real packages and read the repacked
packages back with dpkg-deb and rpm.

Mock justification: `nix` is a stand-in on PATH that writes the package a
`nix bundle` would, because the real bundle embeds the whole closure of `ah`
and needs a full Nix build. It builds it the way the bundler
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
PACKAGE = "agent-harbor-fs"
STORE = f"/nix/store/00000000000000000000000000000000-{PACKAGE}"
MAIN_PROGRAM = "agentharborfs-fuse"
EXTRA_CLIS = ("agentharborfs-daemon",)
FORMATS = ("deb", "rpm")

# The stand-in `nix`: `nix bundle --bundler .#toDEB|.#toRPM .#<pkg> -o <out>`
# runs fpm over $FAKE_BUNDLE_TREE as the bundler does, into a directory
# standing in for the bundle's store path, and makes <out> a symlink to it, as
# `nix -o` does. Anything else is refused, so the test notices if the script
# starts calling `nix` differently. Every call is recorded in $FAKE_NIX_CALLS.
FAKE_NIX = textwrap.dedent("""\
    #!/usr/bin/env bash
    set -euo pipefail
    printf '%s\\n' "$*" >>"$FAKE_NIX_CALLS"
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
    """The tree the bundler packages: the store path and its mainProgram link."""
    tree = root / "tree"
    bin_dir = tree / STORE.lstrip("/") / "bin"
    bin_dir.mkdir(parents=True)
    for name in (MAIN_PROGRAM, *binaries):
        (bin_dir / name).write_text(f"#!/bin/sh\necho {name}\n")
        (bin_dir / name).chmod(0o755)
    (tree / "bin").mkdir()
    (tree / "bin" / MAIN_PROGRAM).symlink_to(f"{STORE}/bin/{MAIN_PROGRAM}")
    return tree


def bin_links(package: Path) -> dict[str, str]:
    """The entries of a package's /bin, each with its link target."""
    links = {}
    if package.suffix == ".deb":
        listing = subprocess.run(["dpkg-deb", "-c", str(package)], capture_output=True, text=True,
                                 check=True).stdout
        for line in listing.splitlines():
            # `lrwxrwxrwx root/root 0 <date> <time> ./bin/<name> -> /nix/store/...`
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
        self.nix_calls = self.work / "nix-calls"

    def run_script(self, work: Path, package_format: str, package: str, tree: Path
                   ) -> subprocess.CompletedProcess[str]:
        # BASH_ENV and exported bash functions are dropped: under `just`,
        # scripts/nix-env.sh points BASH_ENV at a shim exporting a `nix`
        # function that would shadow the stand-in.
        environment = {key: value for key, value in os.environ.items()
                       if key != "BASH_ENV" and not key.startswith("BASH_FUNC_")}
        environment.update({"PATH": self.path, "FAKE_BUNDLE_TREE": str(tree),
                            "FAKE_STORE": str(work / "store"), "FAKE_NIX_CALLS": str(self.nix_calls),
                            "TMPDIR": str(work)})
        return subprocess.run(["bash", str(SCRIPT), package_format, package, "out"], cwd=work,
                              capture_output=True, text=True, env=environment, timeout=300)

    def bundle(self, package_format: str, binaries: tuple[str, ...]) -> tuple[Path, str]:
        work = self.work / package_format
        work.mkdir(exist_ok=True)
        tree = bundle_tree(work / "fixture", binaries)
        result = self.run_script(work, package_format, PACKAGE, tree)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        (package,) = (work / "out").glob(f"*.{package_format}")
        return package, result.stdout

    def test_every_bundled_cli_is_linked_into_bin(self) -> None:
        expected = {name: f"{STORE}/bin/{name}" for name in (MAIN_PROGRAM, *EXTRA_CLIS)}
        for package_format in FORMATS:
            with self.subTest(format=package_format):
                package, _ = self.bundle(package_format, EXTRA_CLIS)
                self.assertEqual(bin_links(package), expected)

    def test_the_whole_agent_harbor_package_is_refused(self) -> None:
        # BPP-M2n: the release stops bundling `agent-harbor`, so the script
        # refuses it before it runs nix, for both formats.
        for package_format in FORMATS:
            with self.subTest(format=package_format):
                work = self.work / f"refused-{package_format}"
                work.mkdir()
                tree = bundle_tree(work / "fixture", EXTRA_CLIS)
                self.nix_calls.unlink(missing_ok=True)
                result = self.run_script(work, package_format, "agent-harbor", tree)
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn("the release bundles only agent-harbor-fs", result.stderr)
                self.assertFalse(self.nix_calls.exists(), "the refused bundle ran nix")
                self.assertFalse((work / "out").exists())

    def test_the_repacked_rpm_keeps_its_name_version_and_files(self) -> None:
        package, _ = self.bundle("rpm", EXTRA_CLIS)
        query = subprocess.run(["rpm", "-qp", "--queryformat", "%{NAME} %{VERSION} %{RELEASE}", str(package)],
                               capture_output=True, text=True, check=True).stdout
        self.assertEqual(query, f"{PACKAGE} 0.6.17 1")
        files = subprocess.run(["rpm", "-qpl", str(package)], capture_output=True, text=True,
                               check=True).stdout.splitlines()
        for name in (MAIN_PROGRAM, *EXTRA_CLIS):
            self.assertIn(f"{STORE}/bin/{name}", files)

    def test_a_cli_missing_from_the_bundle_gets_no_link(self) -> None:
        # Negative control: with no agentharborfs-daemon in the store tree the
        # script skips it with a warning, and the reader finds only the
        # bundler's own link.
        for package_format in FORMATS:
            with self.subTest(format=package_format):
                package, output = self.bundle(package_format, ())
                self.assertEqual(bin_links(package), {MAIN_PROGRAM: f"{STORE}/bin/{MAIN_PROGRAM}"})
                self.assertIn(f"Warning: {STORE}/bin/agentharborfs-daemon not found in package, skipping",
                              output)


if __name__ == "__main__":
    unittest.main()
