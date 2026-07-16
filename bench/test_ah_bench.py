#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import ah_bench  # noqa: E402


class InterposeStatusTests(unittest.TestCase):
    def test_interpose_status_matches_expected_running_repo(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp).resolve()
            status = {
                "state": "running",
                "healthy": True,
                "repo_root": str(repo),
            }

            self.assertTrue(ah_bench._interpose_status_matches_repo(status, repo))

    def test_interpose_status_rejects_stale_repo(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp).resolve()
            stale = repo / "stale"
            status = {
                "state": "running",
                "healthy": True,
                "repo_root": str(stale),
            }

            self.assertFalse(ah_bench._interpose_status_matches_repo(status, repo))

    def test_interpose_status_rejects_unhealthy_or_not_running(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp).resolve()
            self.assertFalse(
                ah_bench._interpose_status_matches_repo(
                    {"state": "running", "healthy": False, "repo_root": str(repo)},
                    repo,
                )
            )
            self.assertFalse(
                ah_bench._interpose_status_matches_repo(
                    {"state": "not_ready", "healthy": True, "repo_root": str(repo)},
                    repo,
                )
            )

    def test_parse_interpose_status_requires_json_object(self) -> None:
        self.assertEqual(
            ah_bench._parse_interpose_status('{"state":"running"}'),
            {"state": "running"},
        )
        self.assertIsNone(ah_bench._parse_interpose_status("not json"))
        self.assertIsNone(ah_bench._parse_interpose_status("[]"))

    def test_interpose_backstore_root_is_optional_path(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            backstore = Path(tmp) / "backstore"
            status = {"backstore_root": str(backstore)}

            self.assertEqual(
                ah_bench._interpose_backstore_root(status),
                backstore.resolve(),
            )
            self.assertIsNone(ah_bench._interpose_backstore_root({}))
            self.assertIsNone(ah_bench._interpose_backstore_root(None))

    def test_interpose_status_is_unmounted(self) -> None:
        self.assertTrue(ah_bench._interpose_status_is_unmounted(None))
        self.assertTrue(
            ah_bench._interpose_status_is_unmounted(
                {"state": "unmounted", "socket_path": ""}
            )
        )
        self.assertFalse(
            ah_bench._interpose_status_is_unmounted(
                {"state": "running", "socket_path": "/tmp/agentfs.sock"}
            )
        )


class NimBootstrapScriptTests(unittest.TestCase):
    @staticmethod
    def _script() -> str:
        return (
            Path(__file__).parent / "scripts/builtin/bench-nim-bootstrap.sh"
        ).read_text()

    def test_nimble_vendor_submodules_are_preseeded(self) -> None:
        script = self._script()

        self.assertIn("ah_preseed_git_submodules()", script)
        self.assertIn("git -C \"$inspect_root\" config -f .gitmodules", script)
        self.assertIn("git -C \"$inspect_root\" ls-tree HEAD \"$submodule_path\"", script)
        self.assertIn("ah_preseed_git_submodules dist/nimble", script)
        self.assertIn("ah_remove_nested_git_dirs_under dist/nimble", script)

    def test_posix_nim_backend_matches_the_wrapped_compiler(self) -> None:
        script = self._script()

        self.assertIn("nim_host_cc=$(command -v cc)", script)
        self.assertIn('"$nim_host_cc" -dM -E -', script)
        self.assertIn("^#define __clang__ ", script)
        self.assertIn('--clang.exe:"$nim_host_cc"', script)
        self.assertIn('--clang.linkerexe:"$nim_host_cc"', script)
        self.assertIn("^#define __GNUC__ ", script)
        self.assertIn('--gcc.exe:"$nim_host_cc"', script)
        self.assertIn('--gcc.linkerexe:"$nim_host_cc"', script)
        self.assertNotIn("--clang.exe:cc", script)
        self.assertNotIn("--clang.linkerexe:cc", script)


class ConfigSelectionTests(unittest.TestCase):
    def test_custom_script_matrix_honors_config_filter(self) -> None:
        matrix = ah_bench._build_script_matrix(
            sandbox="both",
            fs_arg="disable,agentfs-interpose",
        )

        filtered = ah_bench._filter_configs(matrix, "in-place")

        self.assertEqual([config.name for config in filtered], ["in-place"])

    def test_config_filter_preserves_matrix_order(self) -> None:
        matrix = ah_bench._build_script_matrix(
            sandbox="both",
            fs_arg="disable,agentfs-interpose",
        )

        filtered = ah_bench._filter_configs(
            matrix,
            " sandbox-agentfs-interpose, vanilla-worktree ",
        )

        self.assertEqual(
            [config.name for config in filtered],
            ["vanilla-worktree", "sandbox-agentfs-interpose"],
        )


class CellNamePlatformGateTests(unittest.TestCase):
    """The `sandbox-agentfs-fuse*` cell labels advertise POSIX FUSE semantics;
    on Windows the underlying transport is WinFsp, which the matrix
    surfaces separately as `sandbox-agentfs-winfsp*`. Guard the gate so a
    future refactor cannot silently re-emit these Windows-mismatched cells.
    """

    def test_agentfs_fuse_gated_on_windows(self) -> None:
        gates = ah_bench._CELL_NAME_PLATFORM_GATES
        self.assertIn("agentfs-fuse", gates)
        self.assertIn("Windows", gates["agentfs-fuse"])
        self.assertIn("agentfs-winfsp", gates["agentfs-fuse"]["Windows"])

    def test_agentfs_fuse_in_memory_gated_on_windows(self) -> None:
        gates = ah_bench._CELL_NAME_PLATFORM_GATES
        self.assertIn("agentfs-fuse-in-memory", gates)
        self.assertIn("Windows", gates["agentfs-fuse-in-memory"])

    def test_agentfs_fuse_not_gated_on_linux_or_macos(self) -> None:
        gates = ah_bench._CELL_NAME_PLATFORM_GATES
        for host in ("Linux", "Darwin"):
            self.assertNotIn(host, gates.get("agentfs-fuse", {}))
            self.assertNotIn(host, gates.get("agentfs-fuse-in-memory", {}))

    def test_winfsp_cell_is_not_gated_anywhere(self) -> None:
        # `sandbox-agentfs-winfsp` is the Windows-native label — never a
        # candidate for platform gating (it's already Windows-only via
        # `_provider_availability`).
        gates = ah_bench._CELL_NAME_PLATFORM_GATES
        self.assertNotIn("agentfs-winfsp", gates)
        self.assertNotIn("agentfs-winfsp-in-memory", gates)


if __name__ == "__main__":
    unittest.main()
