#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for bump-advisory-db.sh.

The script runs in a scratch copy of the repository layout with `git` and
`nix` replaced by stand-ins that record their arguments, so nothing touches
the network: it moves only the advisory database's pin in flake.nix, updates
only that flake input, and prints the commit message with the snapshot's sha
and date.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / "bump-advisory-db.sh"
OLD = "1" * 40
NEW = "2" * 40
TIP = "3" * 40
FLAKE = f"""{{
  inputs = {{
    other = {{
      url = "github:example/other/{OLD}";
      flake = false;
    }};
    rustsec-advisory-db = {{
      url = "github:rustsec/advisory-db/{OLD}";
      flake = false;
    }};
  }};
}}
"""
GIT = f"""#!/usr/bin/env bash
echo "git $*" >> "$CALLS"
[ "$1" = ls-remote ] && printf '%s\\tHEAD\\n' {TIP}
"""
NIX = """#!/usr/bin/env bash
echo "nix $*" >> "$CALLS"
[ -z "${NIX_FAILS:-}" ] || exit 1
if [ "$1 $2" = "flake metadata" ]; then
  echo '{"locks": {"nodes": {"rustsec-advisory-db": {"locked": {"lastModified": 1797871198}}}}}'
fi
"""


class BumpAdvisoryDb(unittest.TestCase):
    def setUp(self) -> None:
        self.dir = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.dir)
        (self.dir / "scripts").mkdir()
        shutil.copy(SCRIPT, self.dir / "scripts")
        (self.dir / "flake.nix").write_text(FLAKE)
        bin_dir = self.dir / "bin"
        bin_dir.mkdir()
        for name, body in (("git", GIT), ("nix", NIX)):
            (bin_dir / name).write_text(body)
            (bin_dir / name).chmod(0o755)
        self.calls = self.dir / "calls"
        self.env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}", "CALLS": str(self.calls)}

    def bump(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            ["bash", str(self.dir / "scripts" / SCRIPT.name), *args],
            env=self.env,
            capture_output=True,
            text=True,
            check=False,
        )

    def calls_made(self) -> list[str]:
        return self.calls.read_text().splitlines() if self.calls.exists() else []

    def test_a_given_sha_moves_only_the_advisory_database_pin(self) -> None:
        run = self.bump(NEW)
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual((self.dir / "flake.nix").read_text(), FLAKE.replace(f"advisory-db/{OLD}", f"advisory-db/{NEW}"))
        self.assertEqual(self.calls_made(), ["nix flake update rustsec-advisory-db", "nix flake metadata --json"])
        self.assertIn(f"rustsec-advisory-db: snapshot {NEW} (2026-12-21)", run.stdout)

    def test_without_a_sha_it_takes_the_tip_of_the_database(self) -> None:
        run = self.bump()
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertIn(f"advisory-db/{TIP}", (self.dir / "flake.nix").read_text())
        self.assertEqual(self.calls_made()[0], "git ls-remote https://github.com/rustsec/advisory-db HEAD")
        self.assertIn(f"snapshot {TIP} (2026-12-21)", run.stdout)

    def test_a_failed_lock_update_puts_the_old_pin_back(self) -> None:
        self.env["NIX_FAILS"] = "1"
        run = self.bump(NEW)
        self.assertEqual(run.returncode, 1)
        self.assertIn("back at its old pin", run.stderr)
        self.assertEqual((self.dir / "flake.nix").read_text(), FLAKE)

    def test_a_short_or_malformed_sha_is_refused(self) -> None:
        for bad in ("2222222", "main", NEW + "0", "A" * 40):
            with self.subTest(bad=bad):
                run = self.bump(bad)
                self.assertEqual(run.returncode, 2)
                self.assertIn("not a full commit sha", run.stderr)
                self.assertEqual((self.dir / "flake.nix").read_text(), FLAKE)
        self.assertEqual(self.calls_made(), [])

    def test_a_flake_without_exactly_one_pin_is_refused(self) -> None:
        pin = f'      url = "github:rustsec/advisory-db/{OLD}";\n'
        for flake in (FLAKE.replace(pin, ""), FLAKE.replace(pin, pin + pin)):
            with self.subTest(pins=flake.count("rustsec/advisory-db/")):
                (self.dir / "flake.nix").write_text(flake)
                run = self.bump(NEW)
                self.assertEqual(run.returncode, 1)
                self.assertEqual((self.dir / "flake.nix").read_text(), flake)
        self.assertEqual(self.calls_made(), [])


if __name__ == "__main__":
    unittest.main()
