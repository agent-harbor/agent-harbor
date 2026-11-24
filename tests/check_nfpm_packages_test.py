#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The release's check of the nFPM packages it built (IS-M9, G2 to G5).

scripts/check_nfpm_packages.py runs in release.yml's build-linux on dist/,
after the packages are built and before they are uploaded. Before IS-M9 the
release checked no `oq`, no format parity, no upgrade hook and no build
channel in what it shipped
(issues/2026-11-19-the-release-never-checks-oq-in-the-packages-it-ships-and-never-installs-from-the-arch-and-alpine-repositories.org).

A dist/ of real nFPM packages, the four configs in the four formats, named
as nFPM names them, must pass; each defect the check exists for, put into
that directory, must fail it and be named:

- a package missing in one format, or present twice;
- the .apk of agent-harbor without /usr/bin/oq (format parity, oq on PATH);
- the Arch agent-harbor package without post_upgrade() (the G2 defect);
- an `ah` payload whose `--version` reports the dev channel, under
  --ah-channel release (the dev-channel defect).

The script is run as release.yml runs it, a subprocess with exit status.

Mock justification: the payloads are tests/lib/nfpm_packages.py's stand-ins;
the payload `ah` is a script that prints a version line, because the real
one needs the multi-hour Nix build. The check reads the package files, which
are real nFPM output from the real configs.
"""

from __future__ import annotations

import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent / "lib"))
from nfpm_packages import CONFIGS, PACKAGERS, ROOT, build, config_text, require_tools, stage  # noqa: E402

SCRIPT = ROOT / "scripts/check_nfpm_packages.py"


def version_ah(channel: str) -> str:
    suffix = "-dev" if channel == "dev" else ""
    identity = "channel dev, checkout 0123456789ab" if channel == "dev" else "channel release"
    return f"#!/bin/sh\necho 'ah 0.6.17{suffix} (2026-11-20, {identity})'\n"


class ReleasePackageCheckTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        require_tools("nfpm", "bsdtar", "dpkg-deb", "rpm", "rpm2cpio")
        cls.work = Path(tempfile.mkdtemp(prefix="check-nfpm-packages-"))
        cls.release = stage(cls.work / "release-stage", ah_script=version_ah("release"))
        cls.dev = stage(cls.work / "dev-stage", ah_script=version_ah("dev"))
        cls.dist = cls.work / "dist"
        cls.dist.mkdir()
        for name in CONFIGS:
            for packager in PACKAGERS:
                package = build(config_text(name, cls.release), packager, cls.work / "build" / name / packager)
                shutil.copy2(package, cls.dist / package.name)

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def check(self, dist: Path, *options: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run([sys.executable, "-I", str(SCRIPT), *options, str(dist)], capture_output=True,
                              text=True, cwd=ROOT)

    def variant(self, label: str, name: str, packager: str, text: str) -> Path:
        """A copy of dist/ whose <name> <packager> package is built from `text`."""
        dist = self.work / f"dist-{label}"
        shutil.copytree(self.dist, dist)
        (original,) = [path for path in dist.iterdir() if path.name.startswith(f"{name}_" if packager in ("deb", "apk")
                                                                                 else f"{name}-0")
                       and path.name.endswith({"deb": ".deb", "rpm": ".rpm", "apk": ".apk",
                                               "archlinux": ".pkg.tar.zst"}[packager])]
        original.unlink()
        package = build(text, packager, self.work / "build" / label)
        shutil.copy2(package, dist / package.name)
        return dist

    def test_the_built_packages_pass(self) -> None:
        self.assertEqual(len(list(self.dist.iterdir())), 16, "vacuity guard: 4 packages x 4 formats")
        result = self.check(self.dist, "--ah-channel", "release")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("four formats each", result.stdout)

    def test_a_missing_or_doubled_format_is_refused(self) -> None:
        dist = self.work / "dist-missing"
        shutil.copytree(self.dist, dist)
        (rpm,) = dist.glob("agent-harbor-cli-0*.rpm")
        rpm.unlink()
        shutil.copy2(next(dist.glob("agent-harbor_0*.deb")), dist / "agent-harbor_0.6.16-1_amd64.deb")
        result = self.check(dist)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("agent-harbor-cli: expected one rpm package", result.stderr)
        self.assertIn("agent-harbor: expected one deb package", result.stderr)

    def test_an_apk_without_oq_is_refused(self) -> None:
        text = config_text("agent-harbor", self.release)
        entries = re.findall(r"^  - src: .*\n(?:    .*\n)+", text, re.M)
        kept = "".join("  " + line + "\n" for entry in entries if "dst: /usr/bin/oq\n" not in entry
                       for line in entry.splitlines())
        text = text.replace("\n  apk:\n", f"\n  apk:\n    contents:\n{kept}", 1)
        result = self.check(self.variant("no-apk-oq", "agent-harbor", "apk", text))
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("agent-harbor apk: no usr/bin/oq with its payload", result.stderr)
        self.assertIn("usr/bin/oq is only in the deb package of the pair apk/deb", result.stderr)

    def test_an_arch_package_without_post_upgrade_is_refused(self) -> None:
        text = config_text("agent-harbor", self.release)
        hook = "  scripts:\n    postupgrade: " + str(ROOT / "packaging/nfpm/scripts/postinstall.sh") + "\n"
        self.assertEqual(text.count(hook), 2, "vacuity guard: the Arch and apk upgrade hooks")
        text = text.replace(hook, "", 1)
        result = self.check(self.variant("no-post-upgrade", "agent-harbor", "archlinux", text))
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertRegex(result.stderr, r"agent-harbor-0[^ ]*\.pkg\.tar\.zst: has post_install but no post_upgrade")

    def test_a_dev_channel_ah_is_refused_for_a_release(self) -> None:
        dist = self.variant("dev-ah", "agent-harbor", "deb", config_text("agent-harbor", self.dev))
        self.assertEqual(self.check(dist).returncode, 0, "without --ah-channel the channel is not checked")
        result = self.check(dist, "--ah-channel", "release")
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("reports 'ah 0.6.17-dev (2026-11-20, channel dev, checkout 0123456789ab)'", result.stderr)
        self.assertIn("not channel release", result.stderr)


if __name__ == "__main__":
    unittest.main()
