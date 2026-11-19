#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Exercise scripts/build-oq-from-cargo-lock.py, which builds the bundled oq.

The pin is read from this checkout's real Cargo.lock and compared with the
`org-query` source line in it; the refusal cases use small Cargo.lock texts,
because a malformed pin is exactly what the real lock must never contain. The
`cargo install` itself is not run here: it needs the network and a full
release build of oq (minutes), so this suite checks the exact command line
handed to cargo instead. The two failure-path tests pass the real `false` and
`true` programs as the cargo executable (the script's `cargo` parameter): the
justified stand-ins for a cargo that fails, and one that exits 0 without
producing oq, which a real cargo cannot be made to do on demand. Nothing in the
script is patched, and the filesystem is real.
"""

from __future__ import annotations

import importlib.util
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/build-oq-from-cargo-lock.py"

_spec = importlib.util.spec_from_file_location("build_oq_from_cargo_lock", SCRIPT)
assert _spec and _spec.loader
build_oq = importlib.util.module_from_spec(_spec)
sys.modules[_spec.name] = build_oq
_spec.loader.exec_module(build_oq)

REV = "4a2b979480ea1bf1c2ef28133762b5e0006dabd8"
OTHER = "7f255222e6d39d8c2fc1aa130dac297829dae97d"


def lock_with(*sources: str, name: str = "org-query") -> str:
    entries = "".join(
        f'[[package]]\nname = "{name}"\nversion = "0.1.0"\nsource = "{source}"\n\n'
        for source in sources
    )
    return 'version = 4\n\n[[package]]\nname = "ah-cli"\nversion = "0.6.17"\n\n' + entries


class OqPin(unittest.TestCase):
    def test_the_real_cargo_lock_pins_org_query_to_one_commit(self) -> None:
        pin = build_oq.oq_pin(ROOT / "Cargo.lock")
        source = re.search(
            r'name = "org-query"\nversion = "[^"]+"\nsource = "(git\+[^"]+)"',
            (ROOT / "Cargo.lock").read_text(encoding="utf-8"),
        )
        self.assertIsNotNone(source, "Cargo.lock has no git org-query entry")
        self.assertEqual(source.group(1), f"git+{pin.url}?rev={pin.rev}#{pin.rev}")
        self.assertRegex(pin.rev, r"^[0-9a-f]{40}$")
        self.assertEqual(pin.url, "https://github.com/agent-harbor/oq.git")

    def test_print_pin_reports_the_lock_revision(self) -> None:
        result = subprocess.run(
            [sys.executable, str(SCRIPT), "--target", "x86_64-pc-windows-msvc", "--print-pin"],
            text=True,
            capture_output=True,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        pin = build_oq.oq_pin(ROOT / "Cargo.lock")
        self.assertEqual(result.stdout.strip(), f"{pin.url} {pin.rev}")

    def test_a_well_formed_pin_is_parsed(self) -> None:
        pin = build_oq.oq_pin_from_lock_text(
            lock_with(f"git+https://github.com/agent-harbor/oq.git?rev={REV}#{REV}")
        )
        self.assertEqual(pin, build_oq.OqPin("https://github.com/agent-harbor/oq.git", REV))

    def test_malformed_pins_are_refused(self) -> None:
        cases = {
            "no org-query": lock_with(),
            "registry org-query": lock_with("registry+https://github.com/rust-lang/crates.io-index"),
            "branch pin": lock_with(f"git+https://github.com/agent-harbor/oq.git?branch=main#{REV}"),
            "requested and resolved differ": lock_with(
                f"git+https://github.com/agent-harbor/oq.git?rev={REV}#{OTHER}"
            ),
            "extra query parameter": lock_with(
                f"git+https://github.com/agent-harbor/oq.git?rev={REV}&branch=main#{REV}"
            ),
            "short revision": lock_with(
                "git+https://github.com/agent-harbor/oq.git?rev=4a2b979#4a2b979"
            ),
            "two git entries": lock_with(
                f"git+https://github.com/agent-harbor/oq.git?rev={REV}#{REV}",
                f"git+https://github.com/agent-harbor/oq.git?rev={OTHER}#{OTHER}",
            ),
            "not TOML": "[[package]\nname =",
            # Negative control for the package name: a well-formed pin of the
            # package's former name, `oq-core`, is not the pin of `org-query`.
            "only the former oq-core name": lock_with(
                f"git+https://github.com/agent-harbor/oq.git?rev={REV}#{REV}", name="oq-core"
            ),
        }
        for label, text in cases.items():
            with self.subTest(label):
                with self.assertRaises(build_oq.OqPinError):
                    build_oq.oq_pin_from_lock_text(text)


class InstallCommand(unittest.TestCase):
    def test_the_command_builds_exactly_the_pinned_oq_for_the_target(self) -> None:
        pin = build_oq.OqPin("https://github.com/agent-harbor/oq.git", REV)
        root = Path("C:/target dir/x86_64-pc-windows-msvc/oq-install")
        self.assertEqual(
            build_oq.install_command(pin, "x86_64-pc-windows-msvc", root),
            [
                "cargo", "install", "--locked", "--force",
                "--git", "https://github.com/agent-harbor/oq.git",
                "--rev", REV,
                "--target", "x86_64-pc-windows-msvc",
                "--root", str(root),
                "--bin", "oq", "org-query-cli",
            ],
        )
        # The CLI package is `org-query-cli`; the installed binary stays `oq`.
        self.assertEqual(build_oq.OQ_CLI_PACKAGE, "org-query-cli")
        self.assertEqual(build_oq.OQ_BINARY, "oq")
        self.assertEqual(build_oq.OQ_LIBRARY_PACKAGE, "org-query")

    def test_the_executable_name_follows_the_target(self) -> None:
        self.assertEqual(build_oq.oq_file_name("x86_64-pc-windows-msvc"), "oq.exe")
        self.assertEqual(build_oq.oq_file_name("aarch64-pc-windows-msvc"), "oq.exe")
        self.assertEqual(build_oq.oq_file_name("x86_64-unknown-linux-gnu"), "oq")
        self.assertEqual(build_oq.oq_file_name("aarch64-apple-darwin"), "oq")


class Placement(unittest.TestCase):
    def test_the_installed_oq_is_placed_beside_the_cargo_outputs(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            repo = Path(scratch) / "repo"
            repo.mkdir()
            (repo / "Cargo.lock").write_text(
                lock_with(f"git+https://github.com/agent-harbor/oq.git?rev={REV}#{REV}"),
                encoding="utf-8",
            )
            # A real executable script stands in for cargo (a real `cargo
            # install` needs the network and minutes): it writes what cargo
            # install writes, `<--root>/bin/oq.exe`, so the placement after it
            # runs unchanged.
            fake_cargo = Path(scratch) / "cargo"
            fake_cargo.write_text(
                "#!/bin/sh\n"
                'while [ "$1" != "--root" ]; do shift; done\n'
                'mkdir -p "$2/bin" && printf built > "$2/bin/oq.exe"\n',
                encoding="utf-8",
            )
            fake_cargo.chmod(0o755)
            target_root = Path(scratch) / "target"
            placed = build_oq.build_oq(
                repo, target_root, "x86_64-pc-windows-msvc", cargo=str(fake_cargo)
            )
            self.assertEqual(placed, target_root / "x86_64-pc-windows-msvc/release/oq.exe")
            self.assertEqual(placed.read_text(encoding="utf-8"), "built")


class Failures(unittest.TestCase):
    def test_a_failing_cargo_is_reported_and_nothing_is_placed(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            repo = Path(scratch) / "repo"
            repo.mkdir()
            (repo / "Cargo.lock").write_text(
                lock_with(f"git+https://github.com/agent-harbor/oq.git?rev={REV}#{REV}"),
                encoding="utf-8",
            )
            target_root = Path(scratch) / "target"
            # `false` stands in for cargo: a real program that fails, so the
            # error path runs without a network build.
            with self.assertRaises(subprocess.CalledProcessError):
                build_oq.build_oq(repo, target_root, "x86_64-pc-windows-msvc", cargo="false")
            self.assertFalse((target_root / "x86_64-pc-windows-msvc/release/oq.exe").exists())

    def test_a_cargo_that_produces_nothing_is_an_error(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            repo = Path(scratch) / "repo"
            repo.mkdir()
            (repo / "Cargo.lock").write_text(
                lock_with(f"git+https://github.com/agent-harbor/oq.git?rev={REV}#{REV}"),
                encoding="utf-8",
            )
            with self.assertRaises(FileNotFoundError):
                build_oq.build_oq(repo, Path(scratch) / "target", "x86_64-pc-windows-msvc", cargo="true")


if __name__ == "__main__":
    unittest.main(verbosity=2)
