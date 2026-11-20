#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Tests for scripts/check_test_daemon_selection.py.

Each test copies the files the checker reads into a temporary root, applies
one mutation that a real regression would make (dropping one entry point's
selection, or selecting the test daemon globally again), and asserts that the
checker names it. No mock: the checker runs the real nextest guard script and
the real `dev-bin/cargo` shim from the copy; the only stand-in is the "real"
cargo the shim execs, a script that prints AH_DEV_MODE, because running real
cargo would build the workspace to observe one environment variable.
"""

from __future__ import annotations

import re
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

_ROOT = Path(__file__).resolve().parent.parent
if str(_ROOT) not in sys.path:
    sys.path.insert(0, str(_ROOT))

from scripts.check_test_daemon_selection import find_violations  # noqa: E402

_COPIED = (
    "scripts",
    "dev-bin",
    ".config",
    "tests/fskit",
    "nix/devshell.nix",
    "repro.nim",
    ".envrc",
    "bench/ah_bench.py",
)


class CheckTestDaemonSelection(unittest.TestCase):
    def setUp(self) -> None:
        self._scratch = tempfile.TemporaryDirectory()
        self.root = Path(self._scratch.name)
        for relative in _COPIED:
            source = _ROOT / relative
            target = self.root / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            if source.is_dir():
                shutil.copytree(source, target, symlinks=True)
            elif source.exists():
                shutil.copy2(source, target)

    def tearDown(self) -> None:
        self._scratch.cleanup()

    def _edit(self, relative: str, old: str, new: str) -> None:
        path = self.root / relative
        text = path.read_text(encoding="utf-8")
        self.assertIn(old, text, f"mutation target vanished from {relative}")
        path.write_text(text.replace(old, new, 1), encoding="utf-8")

    def _assert_flagged(self, fragment: str) -> None:
        violations = find_violations(self.root)
        self.assertTrue(
            any(fragment in violation for violation in violations),
            f"expected a violation mentioning {fragment!r}, got {violations!r}",
        )

    def test_the_repository_passes(self) -> None:
        self.assertEqual(find_violations(_ROOT), [])

    def test_the_copy_passes(self) -> None:
        self.assertEqual(find_violations(self.root), [])

    def test_runner_without_selection_fails(self) -> None:
        self._edit("scripts/run-test-suite.sh", "\nexport AH_DEV_MODE=1\n", "\n")
        self._assert_flagged("scripts/run-test-suite.sh")

    def test_nextest_guard_without_selection_fails(self) -> None:
        self._edit("scripts/check-test-resource-guard.sh", 'echo "AH_DEV_MODE=1" >>"$NEXTEST_ENV"', ":")
        self._assert_flagged("check-test-resource-guard.sh")

    def test_nextest_profile_without_the_guard_fails(self) -> None:
        path = self.root / ".config/nextest.toml"
        text = path.read_text(encoding="utf-8")
        mutated = re.sub(r"(filter = )'all\(\)'(\nsetup = 'resource-guard')", r"\1'none()'\2", text, count=1)
        self.assertNotEqual(text, mutated)
        path.write_text(mutated, encoding="utf-8")
        self._assert_flagged("profile `default`")

    def test_platform_profile_without_the_guard_fails(self) -> None:
        self._edit(
            ".config/nextest-platform.toml",
            "[[profile.platform-single.scripts]]\nfilter = 'all()'",
            "[[profile.platform-single.scripts]]\nfilter = 'none()'",
        )
        self._assert_flagged("profile `platform-single`")

    def test_cargo_test_shim_without_selection_fails(self) -> None:
        self._edit("dev-bin/cargo", "      export AH_DEV_MODE=1\n", "")
        self._assert_flagged("dev-bin/cargo: an admitted `cargo test -p x`")

    def test_cargo_shim_selecting_for_every_command_fails(self) -> None:
        self._edit("dev-bin/cargo", 'REAL_CARGO="$(real_cargo)"\n', 'REAL_CARGO="$(real_cargo)"\nexport AH_DEV_MODE=1\n')
        self._assert_flagged("`cargo build` runs with")

    def test_cargo_shim_reading_only_the_first_word_fails(self) -> None:
        # The shape before 2026-11-17: `cargo +nightly test` and `cargo -q
        # test` were not intercepted, so they ran without the test daemon.
        self._edit("dev-bin/cargo", 'case "$(cargo_subcommand "$@")" in', 'case "${1:-}" in')
        self._assert_flagged("`cargo +nightly test` runs with")
        self._assert_flagged("`cargo -q test` without AH_TEST_RESOURCE_GUARD=1 was not refused")

    def test_cargo_shim_that_does_not_skip_option_values_fails(self) -> None:
        self._edit("dev-bin/cargo", "      --color | --config | -C | -Z | --explain) skip_value=1 ;;\n", "")
        self._assert_flagged("`cargo --color always test`")

    def test_windows_cargo_shim_reading_only_the_first_word_fails(self) -> None:
        path = self.root / "dev-bin/cargo.cmd"
        text = path.read_bytes().decode("utf-8")
        mutated = text.replace('if /I "%AH_CARGO_SUBCOMMAND%"=="test"', 'if /I "%~1"=="test"', 1)
        self.assertNotEqual(text, mutated)
        path.write_bytes(mutated.encode("utf-8"))
        self._assert_flagged("dev-bin/cargo.cmd: `cargo test` is intercepted only as the first word")

    def test_windows_cargo_shim_without_selection_fails(self) -> None:
        self._edit("dev-bin/cargo.cmd", 'set "AH_DEV_MODE=1"', "rem")
        self._assert_flagged("dev-bin/cargo.cmd")

    def test_daemon_harness_without_selection_fails(self) -> None:
        self._edit("scripts/test-fuse-xattrs.sh", "\nexport AH_DEV_MODE=1\n", "\n")
        self._assert_flagged("scripts/test-fuse-xattrs.sh")

    def test_python_harness_without_selection_fails(self) -> None:
        self._edit("scripts/test-agentharborfs-user-restart.py", 'os.environ["AH_DEV_MODE"] = "1"', "pass")
        self._assert_flagged("scripts/test-agentharborfs-user-restart.py")

    def test_new_daemon_harness_must_select(self) -> None:
        (self.root / "scripts/test-new-daemon-thing.sh").write_text(
            "#!/usr/bin/env bash\nset -euo pipefail\nah-fs-snapshots-daemonctl ping\n", encoding="utf-8"
        )
        self._assert_flagged("scripts/test-new-daemon-thing.sh")

    def test_daemon_stop_script_without_selection_fails(self) -> None:
        # Without it the stop script resolves the production per-user socket
        # and would stop the user's own daemon.
        self._edit("scripts/stop-ah-fs-snapshots-daemon.sh", "\nexport AH_DEV_MODE=1\n", "\n")
        self._assert_flagged("scripts/stop-ah-fs-snapshots-daemon.sh")

    def test_devshell_selecting_globally_fails(self) -> None:
        self._edit(
            "nix/devshell.nix",
            "        export SSL_CERT_FILE=",
            "        export AH_DEV_MODE=1\n        export SSL_CERT_FILE=",
        )
        self._assert_flagged("nix/devshell.nix")

    def test_just_shell_selecting_globally_fails(self) -> None:
        self._edit(
            "scripts/nix-env.sh",
            'if [[ -n "${IN_NIX_SHELL:-}" ]] || [[ -n "${CI:-}" ]]; then\n',
            'if [[ -n "${IN_NIX_SHELL:-}" ]] || [[ -n "${CI:-}" ]]; then\n  export AH_DEV_MODE=1\n',
        )
        self._assert_flagged("scripts/nix-env.sh")

    def test_devshell_selecting_through_a_nix_attribute_fails(self) -> None:
        self._edit(
            "nix/devshell.nix",
            "        export SSL_CERT_FILE=",
            '      AH_DEV_MODE = "1";\n        export SSL_CERT_FILE=',
        )
        self._assert_flagged("nix/devshell.nix")

    def test_sudoers_script_without_selection_fails(self) -> None:
        # It names the drop-in after the test daemon's socket directory;
        # without the selection every worktree would share one drop-in.
        self._edit("scripts/manage-agent-iteration-sudoers.sh", "\nexport AH_DEV_MODE=1\n", "\n")
        self._assert_flagged("scripts/manage-agent-iteration-sudoers.sh")

    def test_windows_dev_env_selecting_globally_fails(self) -> None:
        path = self.root / "repro.nim"
        path.write_text(path.read_text(encoding="utf-8") + '\nsetEnv "AH_DEV_MODE", "1"\n', encoding="utf-8")
        self._assert_flagged("repro.nim")


if __name__ == "__main__":
    unittest.main()
