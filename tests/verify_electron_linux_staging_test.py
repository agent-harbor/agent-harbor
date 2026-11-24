#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The nFPM packages that scripts/verify-electron-linux.sh mounts into a
container must be readable by a container user that is not the file owner.

Release dry run 45320467851 failed its container verify with
`E: Unsupported file /pkg/*.deb given on commandline`: the runner's umask is
077, so the staged directory (mktemp -d) and the copied packages were private,
a user-namespaced container root could not list them, and the glob stayed
literal. This runs the script's own `stage_nfpm_packages` under that umask. It
uses the real function and real files, no mocks; the container itself is not
started (the dry run is the only place that has the host's Docker setup).
"""

import os
import re
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent.parent / "scripts" / "verify-electron-linux.sh"


def stage_function() -> str:
    """The text of stage_nfpm_packages(), cut from the script so that sourcing
    the whole script (which runs the verification) is not needed."""
    match = re.search(r"^stage_nfpm_packages\(\) \{\n.*?^\}\n", SCRIPT.read_text(), re.S | re.M)
    assert match, "stage_nfpm_packages() not found in verify-electron-linux.sh"
    return match.group(0)


class StagedPackagesAreReadable(unittest.TestCase):
    def stage(self, fmt: str, names: list[str]) -> Path:
        source = Path(tempfile.mkdtemp(prefix="stage-src-"))
        for name in names:
            path = source / name
            path.write_bytes(b"package\n")
            path.chmod(0o600)  # what a umask-077 runner downloads
        script = f'{stage_function()}\numask 077\nstage_nfpm_packages {fmt} "{source}"\n'
        out = subprocess.run(
            ["bash", "-c", script], check=True, capture_output=True, text=True
        ).stdout.strip()
        self.addCleanup(subprocess.run, ["rm", "-rf", "--", out, str(source)])
        return Path(out)

    def assert_world_readable(self, staged: Path, expected: int) -> None:
        self.assertTrue(stat.S_IMODE(staged.stat().st_mode) & stat.S_IROTH, "directory")
        self.assertTrue(stat.S_IMODE(staged.stat().st_mode) & stat.S_IXOTH, "directory search")
        files = sorted(staged.iterdir())
        self.assertEqual(len(files), expected)
        for f in files:
            self.assertTrue(f.stat().st_mode & stat.S_IROTH, f"{f.name} is not readable by others")

    def test_deb_directory_and_files_are_readable_by_other_users(self) -> None:
        names = [
            "agent-harbor_1.2.3-1_amd64.deb",
            "agent-harbor-fs_1.2.3-1_amd64.deb",
            "agent-harbor-ai-tools_1.2.3-1_amd64.deb",
        ]
        self.assert_world_readable(self.stage("deb", names), 3)

    def test_rpm_directory_and_files_are_readable_by_other_users(self) -> None:
        names = [
            "agent-harbor-1.2.3-1.x86_64.rpm",
            "agent-harbor-fs-1.2.3-1.x86_64.rpm",
            "agent-harbor-ai-tools-1.2.3-1.x86_64.rpm",
        ]
        self.assert_world_readable(self.stage("rpm", names), 3)


if __name__ == "__main__":
    unittest.main()
