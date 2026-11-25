#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The activation copy clones the payload where it can (BPP-M2p size follow-up).

packaging/nfpm/scripts/postinstall.sh copies the package's versioned payload
(/usr/lib/agent-harbor/pkg/<v>/, about 1 GB with the Electron app) into the
activation store's versions/<v>/. The size follow-up approved with BPP-M2p
(Zahary Karadjov, 2026-11-21) makes it `cp -a --reflink=auto`: on a
filesystem with copy-on-write clones (Btrfs, XFS) the copy takes no space
until either side changes, and elsewhere cp falls back to an ordinary copy
(cp(1)). busybox cp, the .apk's, has no --reflink, so the script probes it and
copies without it there.

Checked, running the real postinstall.sh with its test seams as the developer
(it changes nothing outside the temporary directory when not root):

- the copy is made with --reflink=auto when cp accepts it;
- versions/<v>/ is independent of the package files: changing a package file
  afterwards does not change the activated one (what a clone must preserve);
- with a cp that refuses --reflink (busybox), the copy is still made.

Mock justification: `cp` is a logging wrapper around the real cp, so the
arguments the script passes can be read; the busybox case is that wrapper
refusing --reflink as busybox does. The payload `ah` is a no-op script,
because the activation command is not under test.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
POSTINSTALL = ROOT / "packaging/nfpm/scripts/postinstall.sh"
VERSION = "0.6.18"

LOGGING_CP = """#!/bin/sh
echo "cp $*" >> "{log}"
{refuse}
exec "{real}" "$@"
"""
REFUSE_REFLINK = """for argument in "$@"; do
  case "$argument" in --reflink*) echo "cp: unrecognized option: $argument" >&2; exit 1 ;; esac
done"""


class ActivationCopyTest(unittest.TestCase):
    def setUp(self) -> None:
        self.work = Path(tempfile.mkdtemp(prefix="nfpm-activation-copy-"))
        self.pkg = self.work / "pkg" / VERSION
        (self.pkg / "bin").mkdir(parents=True)
        (self.pkg / "bin/ah").write_text("#!/bin/sh\nexit 0\n")
        (self.pkg / "bin/ah").chmod(0o755)
        (self.pkg / "share").mkdir()
        (self.pkg / "share/payload.txt").write_text("version one\n")
        self.store = self.work / "store"
        self.log = self.work / "cp.log"

    def tearDown(self) -> None:
        shutil.rmtree(self.work, ignore_errors=True)

    def postinstall(self, refuse_reflink: bool) -> subprocess.CompletedProcess[str]:
        shim = self.work / "shim"
        shim.mkdir(exist_ok=True)
        (shim / "cp").write_text(LOGGING_CP.format(log=self.log, real=shutil.which("cp"),
                                                   refuse=REFUSE_REFLINK if refuse_reflink else ""))
        (shim / "cp").chmod(0o755)
        environment = {**os.environ, "PATH": f"{shim}:{os.environ['PATH']}",
                       "AH_ACTIVATION_STORE": str(self.store), "AH_PACKAGE_SOURCE_ROOT": str(self.work / "pkg"),
                       "AH_NFPM_VERSION": VERSION,
                       "AH_NFPM_SYSTEMD_RUNTIME_DIR": str(self.work / "no-systemd"),
                       "AH_NFPM_OPENRC_SERVICE_FILE": str(self.work / "no-openrc"),
                       "AH_NFPM_APPARMOR_DIR": str(self.work / "apparmor")}
        return subprocess.run(["sh", str(POSTINSTALL)], env=environment, capture_output=True, text=True)

    def activated(self) -> Path:
        return self.store / "versions" / VERSION

    def test_the_copy_is_a_reflink_where_cp_supports_it_and_stays_independent(self) -> None:
        result = self.postinstall(refuse_reflink=False)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        calls = self.log.read_text().splitlines()
        self.assertTrue([call for call in calls if call.startswith("cp -a --reflink=auto ")], calls)
        copy = self.activated() / "share/payload.txt"
        self.assertEqual(copy.read_text(), "version one\n")
        (self.pkg / "share/payload.txt").write_text("changed in the package\n")
        self.assertEqual(copy.read_text(), "version one\n", "versions/<v>/ must not share the package's files")
        self.assertTrue(os.access(self.activated() / "bin/ah", os.X_OK))

    def test_a_cp_without_reflink_still_copies(self) -> None:
        result = self.postinstall(refuse_reflink=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        calls = self.log.read_text().splitlines()
        self.assertIn(f"cp -a {self.pkg}/. ", "\n".join(calls) + "\n")
        self.assertEqual((self.activated() / "share/payload.txt").read_text(), "version one\n")


if __name__ == "__main__":
    unittest.main()
