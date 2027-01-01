#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

from __future__ import annotations

import io
import stat
import sys
import tempfile
import unittest
import uuid
from contextlib import ExitStack, redirect_stderr, redirect_stdout
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))

import ah_bench  # noqa: E402
import analyze  # noqa: E402


REPO_ROOT = Path(__file__).resolve().parents[1]


class LoggedBenchTestCase(unittest.TestCase):
    """Give every benchmark-harness test a durable, unique diagnostic log."""

    def setUp(self) -> None:
        log_dir = REPO_ROOT / "target" / "test-logs" / "bench-ah-bench"
        log_dir.mkdir(parents=True, exist_ok=True)
        self.log_path = log_dir / f"{self._testMethodName}-{uuid.uuid4().hex}.log"
        self._log_file = self.log_path.open("w", encoding="utf-8", buffering=1)
        self._log_file.write(f"test={self.id()}\n")
        self._output_capture = ExitStack()
        self._output_capture.enter_context(redirect_stdout(self._log_file))
        self._output_capture.enter_context(redirect_stderr(self._log_file))

    def log(self, message: str) -> None:
        self._log_file.write(message)
        if not message.endswith("\n"):
            self._log_file.write("\n")
        self._log_file.flush()

    def failure_hint(self) -> str:
        self._log_file.flush()
        return f"log={self.log_path} size={self.log_path.stat().st_size}"

    def tearDown(self) -> None:
        result = self._outcome.result
        failed = any(
            error
            for test, error in result.errors + result.failures
            if test is self or getattr(test, "test_case", None) is self
        )
        self._output_capture.close()
        self._log_file.close()
        if failed:
            print(
                f"BENCH_TEST_LOG log={self.log_path} "
                f"size={self.log_path.stat().st_size}"
            )


class TestLogContractTests(LoggedBenchTestCase):
    def test_log_captures_test_stdout_and_stderr(self) -> None:
        stdout_marker = f"stdout-marker-{uuid.uuid4().hex}"
        stderr_marker = f"stderr-marker-{uuid.uuid4().hex}"
        print(stdout_marker)
        print(stderr_marker, file=sys.stderr)
        self._log_file.flush()

        contents = self.log_path.read_text(encoding="utf-8")
        self.assertIn(stdout_marker, contents, self.failure_hint())
        self.assertIn(stderr_marker, contents, self.failure_hint())


class InterposeStatusTests(LoggedBenchTestCase):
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
                {"state": "running", "socket_path": "/tmp/agentharborfs.sock"}
            )
        )


class NimBootstrapScriptTests(LoggedBenchTestCase):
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

    def test_nim_cache_is_relocated_on_windows_too(self) -> None:
        """The compiler cache must land inside the measured workspace on
        every platform, not just POSIX.

        Nim resolves its default cache through
        `compiler/options.nim:getOsCacheDir`, which on Windows is
        `getHomeDir()/"nimcache"` where `getHomeDir()` reads `USERPROFILE`
        — `HOME`/`XDG_CACHE_HOME` are the POSIX spelling only.  With just
        those two exported, the final stock-invocation sanity probe
        (`bin/nim.exe c -r bench_smoke.nim`, the one nim invocation that
        deliberately passes no `--nimcache`) wrote to
        `%USERPROFILE%\\nimcache` — outside the sandbox workspace, where
        AgentHarborFS's outside-workspace write-deny refuses it — and every
        AgentHarborFS bench-nim cell failed *after* all five measured phases had
        already completed.
        """
        script = self._script()

        self.assertIn('export HOME="$repo_root/.bench-home"', script)
        self.assertIn('export XDG_CACHE_HOME="$repo_root/.bench-cache"', script)
        self.assertIn('USERPROFILE="$(cygpath -w "$HOME")"', script)
        self.assertIn("export USERPROFILE", script)


class ConfigSelectionTests(LoggedBenchTestCase):
    def test_custom_script_matrix_honors_config_filter(self) -> None:
        with patch.object(
            ah_bench,
            "_snapshot_supervisor_availability",
            return_value=(True, "test supervisor"),
        ):
            matrix = ah_bench._build_script_matrix(
                sandbox="both",
                fs_arg="disable,agentharborfs-interpose",
            )

        filtered = ah_bench._filter_configs(matrix, "in-place")

        self.assertEqual([config.name for config in filtered], ["in-place"])

    def test_config_filter_preserves_matrix_order(self) -> None:
        with patch.object(
            ah_bench,
            "_snapshot_supervisor_availability",
            return_value=(True, "test supervisor"),
        ):
            matrix = ah_bench._build_script_matrix(
                sandbox="both",
                fs_arg="disable,agentharborfs-interpose",
            )

        filtered = ah_bench._filter_configs(
            matrix,
            " sandbox-agentharborfs-interpose, vanilla-worktree ",
        )

        self.assertEqual(
            [config.name for config in filtered],
            ["vanilla-worktree", "sandbox-agentharborfs-interpose"],
        )


class CellNamePlatformGateTests(LoggedBenchTestCase):
    """The `sandbox-agentharborfs-fuse*` cell labels advertise POSIX FUSE semantics;
    on Windows the underlying transport is WinFsp, which the matrix
    surfaces separately as `sandbox-agentharborfs-winfsp*`. Guard the gate so a
    future refactor cannot silently re-emit these Windows-mismatched cells.
    """

    def test_agentharborfs_fuse_gated_on_windows(self) -> None:
        gates = ah_bench._CELL_NAME_PLATFORM_GATES
        self.assertIn("agentharborfs-fuse", gates)
        self.assertIn("Windows", gates["agentharborfs-fuse"])
        self.assertIn("agentharborfs-winfsp", gates["agentharborfs-fuse"]["Windows"])

    def test_agentharborfs_fuse_in_memory_gated_on_windows(self) -> None:
        gates = ah_bench._CELL_NAME_PLATFORM_GATES
        self.assertIn("agentharborfs-fuse-in-memory", gates)
        self.assertIn("Windows", gates["agentharborfs-fuse-in-memory"])

    def test_agentharborfs_fuse_not_gated_on_linux_or_macos(self) -> None:
        gates = ah_bench._CELL_NAME_PLATFORM_GATES
        for host in ("Linux", "Darwin"):
            self.assertNotIn(host, gates.get("agentharborfs-fuse", {}))
            self.assertNotIn(host, gates.get("agentharborfs-fuse-in-memory", {}))

    def test_winfsp_cell_is_not_gated_anywhere(self) -> None:
        # `sandbox-agentharborfs-winfsp` is the Windows-native label — never a
        # candidate for platform gating (it's already Windows-only via
        # `_provider_availability`).
        gates = ah_bench._CELL_NAME_PLATFORM_GATES
        self.assertNotIn("agentharborfs-winfsp", gates)
        self.assertNotIn("agentharborfs-winfsp-in-memory", gates)


class CacheModeTests(LoggedBenchTestCase):
    """The `--cache-modes` axis must actually reach the sandbox and the script.

    Two guarantees are pinned here, because both are invisible in the report
    if they silently break:

    * `warm-overlay` must pass the host cache to `ah sandbox` as
      `--overlay <dir>` — the Overlay-backed cache class in
      specs/Sandboxing/Local-Sandboxing-on-Windows.md §5.2 ("Read
      existing host data at same path; writes copy-up into session upper;
      discarded at teardown"). Passing it any other way (e.g. `--mount-rw`)
      would let a sandboxed build mutate the operator's real cache.
    * `cold` must pass NO overlay at all, so the cell genuinely measures a
      from-scratch build rather than quietly inheriting a warm cache.

    A third guarantee — that pre-population time is excluded from the measured
    `command` — is covered by `PrepopulateAccountingTests` below.
    """

    @staticmethod
    def _capture_sandbox_argv_and_env(
        extra_env: dict[str, str],
    ) -> dict[str, object]:
        captured: dict[str, object] = {}

        def fake_run(cmd, **kwargs):  # noqa: ANN001, ANN003
            argv = list(cmd)
            captured["argv"] = argv
            captured["env"] = dict(kwargs["env"])
            # Record overlay existence HERE — at launch — because that is the
            # moment the guarantee has to hold, and because the enclosing
            # TemporaryDirectory is gone by the time the caller asserts.
            captured["overlay_exists"] = (
                Path(argv[argv.index("--overlay") + 1]).is_dir()
                if "--overlay" in argv
                else False
            )
            return SimpleNamespace(returncode=0, stdout=b"", stderr=b"")

        config = ah_bench.BenchConfig(
            name="sandbox-agentharborfs-interpose",
            description="AH sandbox, fs-snapshots=agentharborfs-interpose",
            fs_snapshots="agentharborfs-interpose",
        )
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            repo_dir = tmp_path / "repo"
            repo_dir.mkdir()
            script = tmp_path / "bench.sh"
            script.write_text("true\n", encoding="utf-8")
            with ExitStack() as stack:
                stack.enter_context(patch.object(ah_bench.subprocess, "run", fake_run))
                stack.enter_context(
                    patch.object(ah_bench, "check_workspace_clean", return_value=None)
                )
                stack.enter_context(
                    patch.object(ah_bench, "_find_daemon_socket", return_value=None)
                )
                ah_bench.run_custom_script(
                    script_path=script,
                    repo_dir=repo_dir,
                    config=config,
                    ah_binary=tmp_path / "ah",
                    work_dir=tmp_path / "work",
                    extra_env=extra_env,
                )
        return captured  # type: ignore[return-value]

    def test_warm_overlay_cell_passes_the_cache_as_an_overlay(self) -> None:
        cap = self._capture_sandbox_argv_and_env({"AH_BENCH_CACHE_MODE": "warm-overlay"})
        argv, env = cap["argv"], cap["env"]
        self.assertIn(
            "--overlay",
            argv,
            "a warm-overlay cell must hand the host cache to the sandbox as "
            "--overlay, or the build cannot read through to it. "
            f"argv={argv} {self.failure_hint()}",
        )
        self.assertEqual(
            "static" in argv,
            ah_bench.platform.system() == "Linux",
            "on Linux only the static mode applies the overlay, and the sandbox "
            f"refuses it in the other. argv={argv} {self.failure_hint()}",
        )
        overlay_dir = argv[argv.index("--overlay") + 1]
        self.assertEqual(
            env.get("AH_BENCH_CACHE_DIR"),
            overlay_dir,
            "the script must be told the SAME path that was overlaid — the "
            "overlay class is defined by reading host data 'at same path'. "
            f"{self.failure_hint()}",
        )
        self.assertTrue(
            cap["overlay_exists"],
            "the overlay directory must exist AT LAUNCH; `--overlay` on a "
            f"missing path cannot mount. {self.failure_hint()}",
        )

    def test_cold_cell_passes_no_overlay(self) -> None:
        cap = self._capture_sandbox_argv_and_env({"AH_BENCH_CACHE_MODE": "cold"})
        argv, env = cap["argv"], cap["env"]
        self.assertNotIn(
            "--overlay",
            argv,
            "a cold cell must NOT receive an overlay, otherwise it measures a "
            f"warm build while reporting itself as cold. argv={argv} "
            f"{self.failure_hint()}",
        )
        self.assertIsNone(
            env.get("AH_BENCH_CACHE_DIR"),
            f"a cold cell must not advertise a cache directory. {self.failure_hint()}",
        )

    def test_default_is_cold(self) -> None:
        argv = self._capture_sandbox_argv_and_env({})["argv"]
        self.assertNotIn(
            "--overlay",
            argv,
            "omitting AH_BENCH_CACHE_MODE must behave exactly like the "
            f"historical cold run. {self.failure_hint()}",
        )


class PrepopulateAccountingTests(LoggedBenchTestCase):
    """Cache pre-population must not be counted as measured build time.

    Without this, a `warm-overlay` cell would pay for filling the cache inside
    the very number it is meant to improve, so a warm build could look SLOWER
    than a cold one and the comparison would be meaningless.
    """

    def test_prepopulate_marker_is_parsed(self) -> None:
        out = (
            "AH_BENCH_PHASE_END=koch-boot elapsed=1.000 elapsed_ms=1000\n"
            "AH_BENCH_PREPOPULATE_END elapsed=12.345 elapsed_ms=12345\n"
        )
        self.assertEqual(
            analyze.extract_prepopulate_ms(out),
            12345.0,
            f"the prepopulate marker must be parsed. {self.failure_hint()}",
        )

    def test_multiple_prepopulate_brackets_accumulate(self) -> None:
        out = (
            "AH_BENCH_PREPOPULATE_END elapsed=1.000 elapsed_ms=1000\n"
            "AH_BENCH_PREPOPULATE_END elapsed=2.000 elapsed_ms=2000\n"
        )
        self.assertEqual(
            analyze.extract_prepopulate_ms(out),
            3000.0,
            f"every bracket must be counted. {self.failure_hint()}",
        )

    def test_absent_marker_is_zero(self) -> None:
        self.assertEqual(
            analyze.extract_prepopulate_ms("AH_BENCH_PHASE_END=x elapsed=1 elapsed_ms=1000\n"),
            0.0,
            "scripts that never pre-populate (every cold cell, and every "
            f"pre-existing script) must be unaffected. {self.failure_hint()}",
        )


class ScriptedCellBackstoreTests(LoggedBenchTestCase):
    """`--run-script` cells must honour their declared backstore.

    `just bench-nim` runs every cell through `run_custom_script`, which
    used to build its sandbox environment from scratch and never consult
    `BenchConfig.agentharborfs_backstore`.  Consequences:

    * `sandbox-agentharborfs-winfsp-in-memory` ran with the AgentHarborFS host's
      *default* HostFs backstore — the cell measured the same thing as
      `sandbox-agentharborfs-winfsp` while its name, description and report
      column all claimed "in-memory".
    * No scripted cell got the `bench-tmp/` backstore relocation that
      `run_ah_sandbox` applies, so the upper layer landed inside the
      measured checkout and its blobs were counted by the `du -sb`
      working-tree figures the report attributes to the build.
    """

    @staticmethod
    def _capture_sandbox_env(config: ah_bench.BenchConfig) -> dict[str, str]:
        """Run `run_custom_script`'s sandbox arm with `subprocess.run` stubbed
out, returning the environment it would have handed the child."""
        captured: dict[str, dict[str, str]] = {}

        def fake_run(cmd, **kwargs):  # noqa: ANN001, ANN003
            captured["env"] = dict(kwargs["env"])
            return SimpleNamespace(returncode=0, stdout=b"", stderr=b"")

        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            repo_dir = tmp_path / "repo"
            repo_dir.mkdir()
            script = tmp_path / "bench.sh"
            script.write_text("true\n", encoding="utf-8")
            with ExitStack() as stack:
                stack.enter_context(patch.object(ah_bench.subprocess, "run", fake_run))
                stack.enter_context(
                    patch.object(ah_bench, "check_workspace_clean", return_value=None)
                )
                stack.enter_context(patch.object(ah_bench, "_find_daemon_socket", return_value=None))
                ah_bench.run_custom_script(
                    script_path=script,
                    repo_dir=repo_dir,
                    config=config,
                    ah_binary=tmp_path / "ah",
                    work_dir=tmp_path / "work",
                )
        return captured["env"]

    def test_in_memory_scripted_cell_requests_in_memory_backstore(self) -> None:
        env = self._capture_sandbox_env(
            ah_bench.BenchConfig(
                name="sandbox-agentharborfs-winfsp-in-memory",
                description="AH sandbox, fs-snapshots=agentharborfs-fuse, backstore=in-memory",
                fs_snapshots="agentharborfs-fuse",
                agentharborfs_backstore="in-memory",
            )
        )
        self.assertEqual(
            env.get("AH_AGENTHARBORFS_BACKSTORE"),
            "in-memory",
            "the in-memory cell must forward AH_AGENTHARBORFS_BACKSTORE to the AgentHarborFS "
            "host, otherwise it silently measures the default HostFs backstore "
            f"and the cell name is a lie. {self.failure_hint()}",
        )

    def test_hostfs_scripted_cell_relocates_backstore_out_of_the_repo(self) -> None:
        config = ah_bench.BenchConfig(
            name="sandbox-agentharborfs-interpose-hostfs",
            description="AH sandbox, fs-snapshots=agentharborfs-interpose, backstore=hostfs",
            fs_snapshots="agentharborfs-interpose",
            agentharborfs_backstore="hostfs",
        )
        env = self._capture_sandbox_env(config)
        self.assertEqual(env.get("AH_AGENTHARBORFS_BACKSTORE"), "hostfs")
        root = env.get("AH_AGENTHARBORFS_BACKSTORE_ROOT")
        self.assertIsNotNone(
            root,
            f"hostfs cells must pin a per-cell backstore root. {self.failure_hint()}",
        )
        expected = REPO_ROOT / "bench-tmp" / "agentharborfs-backstore" / config.name
        self.assertEqual(Path(root), expected)

    def test_cell_without_backstore_override_leaves_env_untouched(self) -> None:
        env = self._capture_sandbox_env(
            ah_bench.BenchConfig(
                name="sandbox-agentharborfs-winfsp",
                description="AH sandbox, fs-snapshots=agentharborfs-fuse",
                fs_snapshots="agentharborfs-fuse",
            )
        )
        self.assertNotIn("AH_AGENTHARBORFS_BACKSTORE", env)
        self.assertNotIn("AH_AGENTHARBORFS_BACKSTORE_ROOT", env)


class WindowsInterposeSafetyNetCellTests(LoggedBenchTestCase):
    """The `-no-safety-net` interpose arm must be a real cell, not a hand hack.

    `docs/AgentHarborFS-Overhead-Research-Log.md` (2026-09-16 entry, the 2x2
    decomposition table) records that the campaign's central number — FsCore's
    cost with no transport in the data path — had never been measured on a real
    workload, because with the section 5.8 device map installed everything the
    shim does not hook transits `agentharborfs-winfsp-host`. The harness had no
    knowledge of `AGENTHARBORFS_INTERPOSE_SAFETY_NET`, so the only way to get
    that number was an operator-side env export — which applies to every cell
    and leaves the report unable to say which posture produced which number.

    These tests pin the four properties that make it a cell instead:
    the variant parses, it is Windows-only, it forwards the env var through the
    `--run-script` arm that every real-compilation workload uses, and its
    number cannot reach a report without the warning attached.
    """

    def test_variant_suffix_decomposes_to_the_interpose_transport(self) -> None:
        variant = ah_bench._decompose_provider(
            "agentharborfs-interpose-no-safety-net"
        )
        self.log(f"variant={variant!r}")
        self.assertEqual(variant.base, "agentharborfs-interpose", self.failure_hint())
        self.assertTrue(variant.safety_net_off, self.failure_hint())
        self.assertIsNone(variant.backstore, self.failure_hint())

    def test_backstore_and_safety_net_suffixes_compose(self) -> None:
        """Both variant axes are independent and must not shadow each other."""
        variant = ah_bench._decompose_provider(
            "agentharborfs-interpose-hostfs-no-safety-net"
        )
        self.log(f"variant={variant!r}")
        self.assertEqual(variant.base, "agentharborfs-interpose")
        self.assertEqual(variant.backstore, "hostfs")
        self.assertTrue(variant.safety_net_off, self.failure_hint())

    def test_plain_provider_names_are_unchanged_by_decomposition(self) -> None:
        for name in ("disable", "git", "zfs", "btrfs", "agentharborfs-winfsp"):
            variant = ah_bench._decompose_provider(name)
            self.assertEqual(variant.base, name, self.failure_hint())
            self.assertIsNone(variant.backstore, self.failure_hint())
            self.assertFalse(variant.safety_net_off, self.failure_hint())

    def test_cell_is_windows_only(self) -> None:
        """The safety net is the section 5.8 DOS device map — Windows-only.

        Offering the cell on POSIX would advertise a distinction the platform
        does not have (the shim there redirects unaided), so the number would
        be identical to `sandbox-agentharborfs-interpose` while claiming to
        isolate something.
        """
        with patch.object(ah_bench, "IS_WINDOWS", True):
            supported, reason = ah_bench._provider_platform_support(
                "agentharborfs-interpose-no-safety-net"
            )
        self.log(f"windows: supported={supported} reason={reason}")
        self.assertTrue(supported, self.failure_hint())

        for linux, macos in ((True, False), (False, True)):
            with ExitStack() as stack:
                stack.enter_context(patch.object(ah_bench, "IS_WINDOWS", False))
                stack.enter_context(patch.object(ah_bench, "IS_LINUX", linux))
                stack.enter_context(patch.object(ah_bench, "IS_MACOS", macos))
                supported, reason = ah_bench._provider_platform_support(
                    "agentharborfs-interpose-no-safety-net"
                )
            self.log(f"posix(linux={linux}): supported={supported} reason={reason}")
            self.assertFalse(supported, self.failure_hint())
            self.assertIn("Windows-only", reason, self.failure_hint())

    def test_suffix_is_rejected_on_other_transports(self) -> None:
        """There is no safety net to remove from the kernel-mount transport."""
        with patch.object(ah_bench, "IS_WINDOWS", True):
            supported, reason = ah_bench._provider_platform_support(
                "agentharborfs-winfsp-no-safety-net"
            )
        self.log(f"supported={supported} reason={reason}")
        self.assertFalse(supported, self.failure_hint())
        self.assertIn("agentharborfs-interpose", reason, self.failure_hint())

    def test_matrix_cell_carries_env_override_and_caveat(self) -> None:
        with ExitStack() as stack:
            stack.enter_context(patch.object(ah_bench, "IS_WINDOWS", True))
            stack.enter_context(
                patch.object(ah_bench, "_provider_availability", return_value=(True, "stub"))
            )
            matrix = ah_bench._build_script_matrix(
                sandbox="yes", fs_arg="agentharborfs-interpose-no-safety-net"
            )
        self.log(f"matrix={[(c.name, c.windows_interpose_safety_net) for c in matrix]}")
        self.assertEqual(len(matrix), 1, self.failure_hint())
        cell = matrix[0]
        self.assertEqual(
            cell.name, "sandbox-agentharborfs-interpose-no-safety-net",
            self.failure_hint(),
        )
        self.assertEqual(
            cell.fs_snapshots, "agentharborfs-interpose",
            "the cell must still drive the interpose transport — only the "
            f"safety-net posture differs. {self.failure_hint()}",
        )
        self.assertIs(cell.windows_interpose_safety_net, False, self.failure_hint())
        self.assertIsNotNone(
            cell.report_caveat,
            "a cell that is not a shippable posture must carry the warning in "
            f"its own metadata. {self.failure_hint()}",
        )
        self.assertIn("NOT A SHIPPABLE POSTURE", cell.report_caveat)
        self.assertIn("HOST", cell.report_caveat)

    def test_scripted_cell_forwards_the_safety_net_override(self) -> None:
        """`just bench-nim` runs entirely through `run_custom_script`.

        An override that reaches only `run_ah_sandbox` reaches none of the
        real-compilation workloads — exactly the defect that made every
        `*-in-memory` cell silently measure the default backstore.
        """
        env = ScriptedCellBackstoreTests._capture_sandbox_env(
            ah_bench.BenchConfig(
                name="sandbox-agentharborfs-interpose-no-safety-net",
                description="AH sandbox, fs-snapshots=agentharborfs-interpose",
                fs_snapshots="agentharborfs-interpose",
                windows_interpose_safety_net=False,
            )
        )
        self.log(f"AGENTHARBORFS_INTERPOSE_SAFETY_NET={env.get('AGENTHARBORFS_INTERPOSE_SAFETY_NET')!r}")
        self.assertEqual(
            env.get("AGENTHARBORFS_INTERPOSE_SAFETY_NET"),
            "0",
            "without this the cell silently measures the DEFAULT posture "
            "(device map installed, WinFsp host in the path) while its name "
            f"claims to isolate FsCore. {self.failure_hint()}",
        )

    def test_default_posture_cell_leaves_the_env_untouched(self) -> None:
        """The bench must never be the thing that changes the shipping default."""
        env = ScriptedCellBackstoreTests._capture_sandbox_env(
            ah_bench.BenchConfig(
                name="sandbox-agentharborfs-interpose",
                description="AH sandbox, fs-snapshots=agentharborfs-interpose",
                fs_snapshots="agentharborfs-interpose",
            )
        )
        self.assertNotIn(
            "AGENTHARBORFS_INTERPOSE_SAFETY_NET", env, self.failure_hint()
        )

    def test_caveat_reaches_both_report_artifacts(self) -> None:
        """The number must not be quotable without the warning.

        `--run-script` labels cells `"<warmup>/<snap>/<config>"`, so this also
        pins that the caveat survives that relabelling — the detailed JSON and
        the HTML row both key off it.
        """
        cell = ah_bench.BenchConfig(
            name="sandbox-agentharborfs-interpose-no-safety-net",
            description="AH sandbox",
            fs_snapshots="agentharborfs-interpose",
            windows_interpose_safety_net=False,
            report_caveat="MEASUREMENT CONFIGURATION, NOT A SHIPPABLE POSTURE.",
        )
        caveats = ah_bench.cell_caveats_for([cell])
        label = f"none/none/{cell.name}"
        results = {
            "nim-bootstrap": {
                label: [
                    ah_bench.RunResult(
                        config_name=label,
                        project_name="nim-bootstrap",
                        wall_clock_ms=1000.0,
                        exit_code=0,
                        phases={},
                    )
                ]
            }
        }
        detailed = ah_bench.build_detailed_json(results, caveats)
        summary = ah_bench.build_benchmark_json(results, caveats)
        self.log(f"detailed={detailed!r}\nsummary={summary!r}")
        self.assertEqual(
            detailed["projects"]["nim-bootstrap"][label].get("caveat"),
            cell.report_caveat,
            self.failure_hint(),
        )
        wall = [e for e in summary if e["name"].endswith("wall_clock")]
        self.assertEqual(len(wall), 1, self.failure_hint())
        self.assertIn(cell.report_caveat, wall[0]["extra"], self.failure_hint())

    def test_html_template_renders_the_caveat_visibly(self) -> None:
        """A tooltip is not enough — the warning must be on the page."""
        template = (REPO_ROOT / "bench" / "report" / "index.html").read_text(
            encoding="utf-8"
        )
        self.assertIn("cfg.caveat", template, self.failure_hint())
        self.assertIn("config-caveat", template, self.failure_hint())
        self.assertIn("escapeHtml(cfg.caveat)", template, self.failure_hint())


class BuiltinRecipeProviderTests(LoggedBenchTestCase):
    def test_bench_nim_uses_posix_fuse_labels_off_windows(self) -> None:
        with patch.object(ah_bench, "IS_WINDOWS", False):
            providers = ah_bench._script_fs_providers("bench-nim")

        self.log(f"providers={providers!r}")
        self.assertEqual(
            providers,
            [
                "disable",
                "zfs",
                "btrfs",
                "agentharborfs-fuse",
                "agentharborfs-fuse-in-memory",
                "agentharborfs-fskit",
                "agentharborfs-interpose",
            ],
            self.failure_hint(),
        )
        self.assertNotIn("agentharborfs-winfsp", providers, self.failure_hint())
        self.assertNotIn(
            "agentharborfs-interpose-no-safety-net",
            providers,
            "the safety net is the Windows section 5.8 device map; there is "
            f"no POSIX counterpart to ablate. {self.failure_hint()}",
        )

    def test_bench_nim_uses_windows_native_winfsp_labels(self) -> None:
        with patch.object(ah_bench, "IS_WINDOWS", True):
            providers = ah_bench._script_fs_providers("bench-nim")

        self.log(f"providers={providers!r}")
        self.assertEqual(
            providers,
            [
                "disable",
                "zfs",
                "btrfs",
                "agentharborfs-winfsp",
                "agentharborfs-winfsp-in-memory",
                "agentharborfs-fskit",
                "agentharborfs-interpose",
                # The cell that decomposes the Windows overhead: interpose
                # with the section 5.8 device map removed, so FD forwarding
                # is alone in the path and the difference against the cell
                # above is the transport's contribution.
                "agentharborfs-interpose-no-safety-net",
            ],
            self.failure_hint(),
        )
        self.assertNotIn("agentharborfs-fuse", providers, self.failure_hint())

    def test_builtin_recipes_use_platform_native_provider_axes(self) -> None:
        justfile = (REPO_ROOT / "Justfile").read_text(encoding="utf-8")
        nim_recipe = justfile.split("bench-nim *args:", 1)[1].split(
            "\n# Subset of LLVM", 1,
        )[0]
        llvm_recipe = justfile.split("bench-llvm-subset *args:", 1)[1].split(
            "\n# Chromium", 1,
        )[0]

        self.log(f"nim_recipe:\n{nim_recipe}\nllvm_recipe:\n{llvm_recipe}")
        self.assertIn("--fs bench-nim", nim_recipe, self.failure_hint())
        self.assertIn(
            "--fs {{ BENCH_FS_PROVIDERS }}", llvm_recipe, self.failure_hint(),
        )
        self.assertNotIn("--fs disable,agentharborfs", llvm_recipe, self.failure_hint())


class ProviderRuntimeAvailabilityTests(LoggedBenchTestCase):
    def test_linux_zfs_requires_detected_benchmark_root(self) -> None:
        with (
            patch.object(ah_bench, "IS_LINUX", True),
            patch.object(ah_bench, "IS_MACOS", False),
            patch.object(ah_bench, "IS_WINDOWS", False),
            patch.object(ah_bench.shutil, "which", return_value="/run/current-system/sw/bin/zfs"),
        ):
            available, reason = ah_bench._provider_availability(
                "zfs", test_fs_roots={},
            )

        self.log(f"available={available}\nreason={reason}")
        self.assertFalse(available, self.failure_hint())
        self.assertIn("AH_test_zfs/test_dataset", reason, self.failure_hint())
        self.assertIn("just create-test-filesystems", reason, self.failure_hint())

    def test_detected_root_must_exist_and_be_writable(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            missing = Path(tmp) / "missing-zfs-root"
            with (
                patch.object(ah_bench, "IS_LINUX", True),
                patch.object(ah_bench, "IS_MACOS", False),
                patch.object(ah_bench, "IS_WINDOWS", False),
                patch.object(ah_bench.shutil, "which", return_value="/usr/bin/zfs"),
            ):
                available, reason = ah_bench._provider_availability(
                    "zfs", test_fs_roots={"zfs": missing},
                )

        self.log(f"available={available}\nreason={reason}")
        self.assertFalse(available, self.failure_hint())
        self.assertIn("not a directory", reason, self.failure_hint())
        self.assertIn(str(missing), reason, self.failure_hint())

    def test_stale_btrfs_mount_directory_is_not_runtime_available(self) -> None:
        ext4_stat = ah_bench.subprocess.CompletedProcess(
            args=[], returncode=0, stdout="ext2/ext3\n", stderr="",
        )
        with tempfile.TemporaryDirectory() as tmp:
            stale_mount = Path(tmp) / "test_subvol"
            stale_mount.mkdir()
            with (
                patch.object(ah_bench, "IS_LINUX", True),
                patch.object(ah_bench, "IS_MACOS", False),
                patch.object(ah_bench, "IS_WINDOWS", False),
                patch.object(ah_bench.shutil, "which", return_value="/usr/bin/btrfs"),
                patch.object(ah_bench.subprocess, "run", return_value=ext4_stat),
            ):
                available, reason = ah_bench._provider_availability(
                    "btrfs", test_fs_roots={"btrfs": stale_mount},
                )

        self.log(f"available={available}\nreason={reason}")
        self.assertFalse(available, self.failure_hint())
        self.assertIn("not mounted as Btrfs", reason)
        self.assertIn("ext2/ext3", reason)

    def test_btrfs_root_inode_survives_unprivileged_tree_search(self) -> None:
        permission_denied = ah_bench.subprocess.CompletedProcess(
            args=[],
            returncode=1,
            stdout="",
            stderr="ERROR: Could not search B-tree: Operation not permitted\n",
        )
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with (
                patch.object(
                    ah_bench.subprocess,
                    "run",
                    return_value=permission_denied,
                ),
                patch.object(
                    ah_bench.Path,
                    "stat",
                    return_value=SimpleNamespace(st_ino=256),
                ),
            ):
                available, reason = ah_bench._btrfs_root_is_subvolume(root)

        self.log(f"available={available}\nreason={reason}")
        self.assertTrue(available, self.failure_hint())
        self.assertIn("inode 256", reason, self.failure_hint())
        self.assertIn("Operation not permitted", reason, self.failure_hint())

    def test_btrfs_non_root_inode_rejects_failed_tree_search(self) -> None:
        permission_denied = ah_bench.subprocess.CompletedProcess(
            args=[],
            returncode=1,
            stdout="",
            stderr="ERROR: Could not search B-tree: Operation not permitted\n",
        )
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with (
                patch.object(
                    ah_bench.subprocess,
                    "run",
                    return_value=permission_denied,
                ),
                patch.object(
                    ah_bench.Path,
                    "stat",
                    return_value=SimpleNamespace(st_ino=4096),
                ),
            ):
                available, reason = ah_bench._btrfs_root_is_subvolume(root)

        self.log(f"available={available}\nreason={reason}")
        self.assertFalse(available, self.failure_hint())
        self.assertIn("expected 256", reason, self.failure_hint())

    def test_list_providers_reports_actual_root_absence(self) -> None:
        output = io.StringIO()
        with (
            patch.object(ah_bench, "IS_LINUX", True),
            patch.object(ah_bench, "IS_MACOS", False),
            patch.object(ah_bench, "IS_WINDOWS", False),
            patch.object(ah_bench, "_bench_nim_fs_providers", return_value=["zfs"]),
            patch.object(ah_bench.shutil, "which", return_value="/usr/bin/zfs"),
            redirect_stdout(output),
        ):
            ah_bench._print_provider_availability({})

        rendered = output.getvalue()
        self.log(rendered)
        self.assertIn("Detected benchmark roots: none", rendered, self.failure_hint())
        self.assertIn("✗ zfs", rendered, self.failure_hint())
        self.assertIn("just create-test-filesystems", rendered, self.failure_hint())
        self.assertIn(
            "Currently runnable cells: ['in-place', 'vanilla-worktree']", rendered,
        )
        self.assertIn(
            "Unavailable requested cells that block `just bench-nim`: "
            "['sandbox-zfs']",
            rendered,
        )
        run_line = next(
            line
            for line in rendered.splitlines()
            if line.startswith("Currently runnable cells:")
        )
        self.assertNotIn("sandbox-zfs", run_line)

    def test_interpose_requires_responsive_snapshots_supervisor(self) -> None:
        with (
            patch.object(ah_bench, "IS_LINUX", True),
            patch.object(ah_bench, "IS_MACOS", False),
            patch.object(ah_bench, "IS_WINDOWS", False),
            patch.object(ah_bench, "find_binary", return_value=None),
        ):
            available, reason = ah_bench._provider_availability(
                "agentharborfs-interpose", test_fs_roots={},
            )

        self.log(f"available={available}\nreason={reason}")
        self.assertFalse(available, self.failure_hint())
        self.assertIn("ah-fs-snapshots-daemonctl", reason)
        self.assertIn("just start-ah-fs-snapshots-daemon", reason)

    def test_interpose_accepts_responsive_snapshots_supervisor(self) -> None:
        completed = ah_bench.subprocess.CompletedProcess(
            args=[], returncode=0, stdout="pong\n", stderr="",
        )
        with (
            patch.object(ah_bench, "IS_LINUX", True),
            patch.object(ah_bench, "IS_MACOS", False),
            patch.object(ah_bench, "IS_WINDOWS", False),
            patch.object(ah_bench, "find_binary", return_value=Path("/fake/daemonctl")),
            patch.object(ah_bench.subprocess, "run", return_value=completed),
        ):
            available, reason = ah_bench._provider_availability(
                "agentharborfs-interpose", test_fs_roots={},
            )

        self.log(f"available={available}\nreason={reason}")
        self.assertTrue(available, self.failure_hint())
        self.assertIn("responded", reason)

    def test_agentharborfs_auto_requires_explicit_transport(self) -> None:
        with (
            patch.object(ah_bench, "IS_LINUX", True),
            patch.object(ah_bench, "IS_MACOS", False),
            patch.object(ah_bench, "IS_WINDOWS", False),
        ):
            available, reason = ah_bench._provider_availability(
                "agentharborfs", test_fs_roots={},
            )

        self.log(f"available={available}\nreason={reason}")
        self.assertFalse(available, self.failure_hint())
        self.assertIn("explicit AgentHarborFS transport", reason)

    def test_system_wide_rejects_posix_fuse_repo_outside_mount(self) -> None:
        with (
            patch.object(ah_bench, "IS_LINUX", True),
            patch.object(ah_bench, "IS_MACOS", False),
            patch.object(ah_bench, "IS_WINDOWS", False),
        ):
            available, reason = ah_bench._provider_availability(
                "agentharborfs-fuse",
                test_fs_roots={},
                system_wide=True,
            )

        self.log(f"available={available}\nreason={reason}")
        self.assertFalse(available, self.failure_hint())
        self.assertIn("source repo must live below", reason)
        self.assertIn("omit `--system-wide`", reason)


class RequestedScriptCellTests(LoggedBenchTestCase):
    def test_bench_nim_axis_makes_supported_missing_provider_blocking(self) -> None:
        with (
            patch.object(ah_bench, "IS_LINUX", True),
            patch.object(ah_bench, "IS_MACOS", False),
            patch.object(ah_bench, "IS_WINDOWS", False),
            patch.object(
                ah_bench, "_bench_nim_fs_providers", return_value=["disable", "zfs"],
            ),
            patch.object(ah_bench.shutil, "which", return_value="/usr/bin/zfs"),
        ):
            failures = ah_bench._requested_unavailable_script_cells(
                sandbox="both",
                fs_arg="bench-nim",
                selected_names=None,
                test_fs_roots={},
                system_wide=False,
            )

        self.log(f"failures={failures!r}")
        self.assertEqual([name for name, _ in failures], ["sandbox-zfs"])

    def test_explicit_supported_cell_without_root_is_preflight_failure(self) -> None:
        with (
            patch.object(ah_bench, "IS_LINUX", True),
            patch.object(ah_bench, "IS_MACOS", False),
            patch.object(ah_bench, "IS_WINDOWS", False),
            patch.object(ah_bench.shutil, "which", return_value="/usr/bin/zfs"),
        ):
            failures = ah_bench._requested_unavailable_script_cells(
                sandbox="both",
                fs_arg="disable,zfs",
                selected_names=None,
                test_fs_roots={},
                system_wide=False,
            )

        self.log(f"failures={failures!r}")
        self.assertEqual(len(failures), 1, self.failure_hint())
        self.assertEqual(failures[0][0], "sandbox-zfs", self.failure_hint())
        self.assertIn("just create-test-filesystems", failures[0][1])

    def test_all_available_keeps_missing_runtime_cell_as_surfaced_skip(self) -> None:
        with (
            patch.object(ah_bench, "IS_LINUX", True),
            patch.object(ah_bench, "IS_MACOS", False),
            patch.object(ah_bench, "IS_WINDOWS", False),
            patch.object(ah_bench.shutil, "which", return_value="/usr/bin/zfs"),
        ):
            failures = ah_bench._requested_unavailable_script_cells(
                sandbox="yes",
                fs_arg="all",
                selected_names=None,
                test_fs_roots={},
                system_wide=False,
            )
            output = io.StringIO()
            with redirect_stdout(output):
                matrix = ah_bench._build_script_matrix(
                    sandbox="yes",
                    fs_arg="zfs",
                    test_fs_roots={},
                )

        self.log(f"failures={failures!r}\nmatrix={matrix!r}\n{output.getvalue()}")
        self.assertEqual(failures, [], self.failure_hint())
        self.assertEqual(matrix, [], self.failure_hint())
        self.assertIn("Skipping sandbox-zfs", output.getvalue(), self.failure_hint())
        self.assertIn("just create-test-filesystems", output.getvalue())

    def test_explicit_config_selection_makes_all_mode_cell_required(self) -> None:
        with (
            patch.object(ah_bench, "IS_LINUX", True),
            patch.object(ah_bench, "IS_MACOS", False),
            patch.object(ah_bench, "IS_WINDOWS", False),
            patch.object(ah_bench.shutil, "which", return_value="/usr/bin/zfs"),
        ):
            failures = ah_bench._requested_unavailable_script_cells(
                sandbox="both",
                fs_arg="all",
                selected_names="in-place,sandbox-zfs",
                test_fs_roots={},
                system_wide=False,
            )

        self.log(f"failures={failures!r}")
        self.assertEqual([cell for cell, _ in failures], ["sandbox-zfs"])

    def test_cross_platform_only_cell_remains_non_fatal_skip(self) -> None:
        with (
            patch.object(ah_bench, "IS_LINUX", True),
            patch.object(ah_bench, "IS_MACOS", False),
            patch.object(ah_bench, "IS_WINDOWS", False),
        ):
            failures = ah_bench._requested_unavailable_script_cells(
                sandbox="yes",
                fs_arg="agentharborfs-fskit",
                selected_names=None,
                test_fs_roots={},
                system_wide=False,
            )

        self.log(f"failures={failures!r}")
        self.assertEqual(failures, [], self.failure_hint())

    def test_config_outside_requested_fs_matrix_is_preflight_failure(self) -> None:
        failures = ah_bench._requested_unavailable_script_cells(
            sandbox="yes",
            fs_arg="disable",
            selected_names="sandbox-zfs",
            test_fs_roots={},
            system_wide=False,
        )

        self.log(f"failures={failures!r}")
        self.assertEqual([name for name, _ in failures], ["sandbox-zfs"])
        self.assertIn("not part of the requested", failures[0][1])

    def test_unknown_custom_config_selection_is_preflight_failure(self) -> None:
        failures = ah_bench._requested_unavailable_script_cells(
            sandbox="both",
            fs_arg="disable",
            selected_names="vanilla-worktree,sandbox-typo",
            test_fs_roots={},
            system_wide=False,
        )

        self.log(f"failures={failures!r}")
        self.assertEqual([name for name, _ in failures], ["sandbox-typo"])
        self.assertIn("available selections", failures[0][1])


class RequestedStandardConfigTests(LoggedBenchTestCase):
    def test_explicit_unavailable_standard_config_is_preflight_failure(self) -> None:
        with (
            patch.object(ah_bench, "IS_LINUX", True),
            patch.object(ah_bench, "IS_MACOS", False),
            patch.object(ah_bench, "IS_WINDOWS", False),
            patch.object(ah_bench.shutil, "which", return_value="/usr/bin/zfs"),
        ):
            failures = ah_bench._requested_unavailable_standard_configs(
                "ah-zfs",
                test_fs_roots={},
                system_wide=False,
            )

        self.log(f"failures={failures!r}")
        self.assertEqual([name for name, _ in failures], ["ah-zfs"])
        self.assertIn("AH_test_zfs/test_dataset", failures[0][1])
        self.assertIn("just create-test-filesystems", failures[0][1])

    def test_explicit_unknown_standard_config_is_preflight_failure(self) -> None:
        failures = ah_bench._requested_unavailable_standard_configs(
            "vanilla,ah-does-not-exist",
            test_fs_roots={},
            system_wide=False,
        )

        self.log(f"failures={failures!r}")
        self.assertEqual([name for name, _ in failures], ["ah-does-not-exist"])
        self.assertIn("unknown config", failures[0][1])

    def test_default_standard_matrix_does_not_make_optional_configs_required(self) -> None:
        failures = ah_bench._requested_unavailable_standard_configs(
            None,
            test_fs_roots={},
            system_wide=False,
        )

        self.log(f"failures={failures!r}")
        self.assertEqual(failures, [], self.failure_hint())


class BenchRuntimeSweepTests(LoggedBenchTestCase):
    def test_main_acquires_global_lock_before_ensuring_binary(self) -> None:
        class StopAfterEnsure(RuntimeError):
            pass

        events: list[str] = []
        lock_handle = object()

        def acquire_lock(_lock_dir: Path) -> object:
            events.append("lock")
            return lock_handle

        def register_cleanup(_callback: object, registered_handle: object) -> None:
            self.assertIs(registered_handle, lock_handle)
            events.append("register-lock-cleanup")

        def ensure_binary(_name: str, _override: str | None = None) -> Path:
            events.append("ensure-binary")
            return Path("/fake/ah")

        def stop_loading(_catalog_path: Path) -> dict[str, ah_bench.ProjectDef]:
            events.append("load-projects")
            raise StopAfterEnsure

        with (
            patch.object(ah_bench.sys, "argv", ["ah_bench.py", "--no-rebuild"]),
            patch.object(ah_bench, "_SKIP_REBUILD", False),
            patch.object(
                ah_bench, "_acquire_benchmark_lock", side_effect=acquire_lock,
            ),
            patch.object(ah_bench.atexit, "register", side_effect=register_cleanup),
            patch.object(ah_bench, "ensure_binary", side_effect=ensure_binary),
            patch.object(ah_bench, "load_projects", side_effect=stop_loading),
            self.assertRaises(StopAfterEnsure),
        ):
            ah_bench.main()

        self.log(f"events={events!r}")
        self.assertEqual(
            events,
            ["lock", "register-lock-cleanup", "ensure-binary", "load-projects"],
            self.failure_hint(),
        )

    def test_real_process_liveness_detects_current_process(self) -> None:
        alive = ah_bench._process_is_alive(ah_bench.os.getpid())

        self.log(f"pid={ah_bench.os.getpid()} alive={alive}")
        self.assertTrue(alive, self.failure_hint())

    def test_process_liveness_tracks_real_child_lifecycle(self) -> None:
        child = ah_bench.subprocess.Popen(
            [sys.executable, "-c", "import time; time.sleep(30)"],
            stdout=ah_bench.subprocess.PIPE,
            stderr=ah_bench.subprocess.PIPE,
        )
        try:
            live_before_wait = ah_bench._process_is_alive(child.pid)
        finally:
            child.terminate()
            try:
                stdout, stderr = child.communicate(timeout=5)
            except ah_bench.subprocess.TimeoutExpired:
                child.kill()
                stdout, stderr = child.communicate(timeout=5)

        live_after_wait = ah_bench._process_is_alive(child.pid)
        self.log(
            f"pid={child.pid}\nlive_before_wait={live_before_wait}\n"
            f"live_after_wait={live_after_wait}\nstdout={stdout!r}\nstderr={stderr!r}"
        )
        self.assertTrue(live_before_wait, self.failure_hint())
        self.assertFalse(live_after_wait, self.failure_hint())

    def test_global_lock_rejects_distinct_worktree_harness(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            lock_dir = root / "global-user-lock"
            worktree_a_runtime = root / "worktree-a" / "tmp" / "bench-runtime"
            worktree_b_runtime = root / "worktree-b" / "tmp" / "bench-runtime"
            worktree_a_runtime.mkdir(parents=True)
            worktree_b_runtime.mkdir(parents=True)
            ready = root / "child-ready"
            release = root / "child-release"
            child_code = """
import sys
import time
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import ah_bench
lock = ah_bench._acquire_benchmark_lock(Path(sys.argv[2]))
Path(sys.argv[3]).write_text("ready\\n")
deadline = time.monotonic() + 10
while not Path(sys.argv[4]).exists() and time.monotonic() < deadline:
    time.sleep(0.02)
ah_bench._release_benchmark_lock(lock)
"""
            child = ah_bench.subprocess.Popen(
                [
                    sys.executable,
                    "-c",
                    child_code,
                    str(Path(__file__).resolve().parent),
                    str(lock_dir),
                    str(ready),
                    str(release),
                ],
                stdout=ah_bench.subprocess.PIPE,
                stderr=ah_bench.subprocess.PIPE,
                text=True,
            )
            raised = None
            stdout = ""
            stderr = ""
            ready_observed = False
            try:
                deadline = ah_bench.time.monotonic() + 5
                while not ready.exists() and ah_bench.time.monotonic() < deadline:
                    if child.poll() is not None:
                        break
                    ah_bench.time.sleep(0.02)
                ready_observed = ready.exists()
                if ready_observed:
                    with self.assertRaises(
                        ah_bench.BenchmarkAlreadyRunningError,
                    ) as raised:
                        ah_bench._acquire_benchmark_lock(lock_dir)
            finally:
                release.write_text("release\n")
                if child.poll() is None:
                    try:
                        stdout, stderr = child.communicate(timeout=5)
                    except ah_bench.subprocess.TimeoutExpired:
                        child.kill()
                        stdout, stderr = child.communicate(timeout=5)
                else:
                    stdout, stderr = child.communicate(timeout=5)

            replacement = ah_bench._acquire_benchmark_lock(lock_dir)
            ah_bench._release_benchmark_lock(replacement)

        self.log(
            f"worktree_a_runtime={worktree_a_runtime}\n"
            f"worktree_b_runtime={worktree_b_runtime}\n"
            f"ready_observed={ready_observed}\n"
            f"contention_error={raised.exception if raised else None}\n"
            f"child_stdout={stdout}\nchild_stderr={stderr}"
        )
        self.assertTrue(ready_observed, self.failure_hint())
        self.assertIsNotNone(raised, self.failure_hint())
        self.assertIn("another benchmark harness", str(raised.exception))
        self.assertIn("Wait for it to finish", str(raised.exception))

    def test_global_lock_metadata_is_private_and_excludes_arguments(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            lock_dir = Path(tmp) / "per-user-benchmark-lock"
            sensitive_argument = "--token=must-not-be-persisted"
            with patch.object(
                ah_bench.sys, "argv", ["ah_bench.py", sensitive_argument],
            ):
                handle = ah_bench._acquire_benchmark_lock(lock_dir)
            try:
                lock_path = lock_dir / ah_bench._BENCH_RUNTIME_LOCK_FILE
                contents = lock_path.read_text(encoding="utf-8")
                owner = ah_bench.json.loads(contents)
                directory_mode = stat.S_IMODE(lock_dir.stat().st_mode)
                lock_mode = stat.S_IMODE(lock_path.stat().st_mode)
            finally:
                ah_bench._release_benchmark_lock(handle)

        self.log(
            f"owner={owner!r}\ndirectory_mode={directory_mode:o}\n"
            f"lock_mode={lock_mode:o}"
        )
        self.assertEqual(set(owner), {"pid", "started_ns"}, self.failure_hint())
        self.assertNotIn(sensitive_argument, contents, self.failure_hint())
        if not ah_bench.IS_WINDOWS:
            self.assertEqual(directory_mode, 0o700, self.failure_hint())
            self.assertEqual(lock_mode, 0o600, self.failure_hint())

    def test_sweep_removes_only_owned_run_with_dead_process(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            parent = Path(tmp) / "bench-runtime"
            parent.mkdir()
            live = parent / "ah-bench-live"
            stale = parent / "ah-bench-stale"
            unowned = parent / "ah-bench-legacy"
            malformed = parent / "ah-bench-malformed"
            unrelated = parent / "other-tool-state"
            for child in (live, stale, unowned, malformed, unrelated):
                child.mkdir()
            (live / ah_bench._BENCH_RUNTIME_OWNER_FILE).write_text('{"pid": 101}\n')
            (stale / ah_bench._BENCH_RUNTIME_OWNER_FILE).write_text('{"pid": 202}\n')
            (malformed / ah_bench._BENCH_RUNTIME_OWNER_FILE).write_text("not-json\n")

            stdout = io.StringIO()
            stderr = io.StringIO()
            with (
                patch.object(ah_bench, "_process_is_alive", side_effect=lambda pid: pid == 101),
                redirect_stdout(stdout),
                redirect_stderr(stderr),
            ):
                removed = ah_bench._sweep_stale_bench_runtime(parent)

            self.log(f"stdout:\n{stdout.getvalue()}\nstderr:\n{stderr.getvalue()}")
            self.log(f"removed={removed!r}")
            self.assertEqual(removed, [stale], self.failure_hint())
            self.assertTrue(parent.is_dir(), self.failure_hint())
            self.assertTrue(live.is_dir(), self.failure_hint())
            self.assertFalse(stale.exists(), self.failure_hint())
            self.assertTrue(unowned.is_dir(), self.failure_hint())
            self.assertTrue(malformed.is_dir(), self.failure_hint())
            self.assertTrue(unrelated.is_dir(), self.failure_hint())
            self.assertIn("Retaining unowned", stderr.getvalue())
            self.assertIn("invalid owner marker", stderr.getvalue())

    def test_new_run_root_does_not_remove_live_sibling_or_shared_parent(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            workspace_tmp = Path(tmp)
            parent = workspace_tmp / "bench-runtime"
            parent.mkdir()
            shared_hostfs = workspace_tmp / "agentharborfs-hostfs"
            shared_hostfs.mkdir()
            (shared_hostfs / "active-content").write_text("must survive\n")
            live = parent / "ah-bench-existing-live-run"
            live.mkdir()
            (live / ah_bench._BENCH_RUNTIME_OWNER_FILE).write_text('{"pid": 303}\n')

            with patch.object(ah_bench, "_process_is_alive", return_value=True):
                run_root = ah_bench._create_bench_runtime_root(parent)

            owner = ah_bench.json.loads(
                (run_root / ah_bench._BENCH_RUNTIME_OWNER_FILE).read_text()
            )
            self.log(
                f"parent={parent}\nlive={live}\nrun_root={run_root}\nowner={owner!r}"
            )
            self.assertTrue(parent.is_dir(), self.failure_hint())
            self.assertEqual(
                (shared_hostfs / "active-content").read_text(),
                "must survive\n",
                self.failure_hint(),
            )
            self.assertTrue(live.is_dir(), self.failure_hint())
            self.assertTrue(run_root.is_dir(), self.failure_hint())
            self.assertNotEqual(run_root, live, self.failure_hint())
            self.assertEqual(owner["pid"], ah_bench.os.getpid(), self.failure_hint())
            self.assertTrue(run_root.name.startswith(ah_bench._BENCH_RUNTIME_PREFIX))

    def test_keep_clones_marker_survives_later_dead_owner_sweep(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            parent = Path(tmp) / "bench-runtime"
            parent.mkdir()
            run_root = ah_bench._create_bench_runtime_root(parent)
            ah_bench._mark_bench_runtime_retained(run_root)

            with patch.object(ah_bench, "_process_is_alive", return_value=False):
                removed = ah_bench._sweep_stale_bench_runtime(parent)

            owner = ah_bench.json.loads(
                (run_root / ah_bench._BENCH_RUNTIME_OWNER_FILE).read_text()
            )
            self.log(f"run_root={run_root}\nowner={owner!r}\nremoved={removed!r}")
            self.assertEqual(removed, [], self.failure_hint())
            self.assertTrue(run_root.is_dir(), self.failure_hint())
            self.assertIs(owner.get("keep"), True, self.failure_hint())


class FailedRunArtifactTests(LoggedBenchTestCase):
    def test_snapshot_artifacts_are_mode_identifiable_and_collision_safe(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            fake_root = Path(tmp)
            diagnostic_output = io.StringIO()
            with (
                patch.object(ah_bench, "REPO_ROOT", fake_root),
                patch.object(ah_bench.time, "strftime", return_value="20260716-120000"),
                patch.object(ah_bench.time, "time_ns", return_value=123456789),
                redirect_stderr(diagnostic_output),
            ):
                none_paths = ah_bench.save_failed_run_logs(
                    "nim.bootstrap",
                    "sandbox-agentharborfs-fuse",
                    "none stdout",
                    "none stderr",
                    snapshot_mode="none",
                )
                taken_paths = ah_bench.save_failed_run_logs(
                    "nim.bootstrap",
                    "sandbox-agentharborfs-fuse",
                    "taken stdout",
                    "taken stderr",
                    snapshot_mode="taken",
                )
                repeated_none_paths = ah_bench.save_failed_run_logs(
                    "nim.bootstrap",
                    "sandbox-agentharborfs-fuse",
                    "second none stdout",
                    "second none stderr",
                    snapshot_mode="none",
                )

            all_paths = [*none_paths, *taken_paths, *repeated_none_paths]
            self.log(diagnostic_output.getvalue())
            self.log("\n".join(str(path) for path in all_paths))
            self.assertEqual(len(set(all_paths)), 6, self.failure_hint())
            self.assertTrue(all(path.exists() for path in all_paths), self.failure_hint())
            self.assertTrue(all("snap-none" in path.name for path in none_paths))
            self.assertTrue(all("snap-taken" in path.name for path in taken_paths))
            self.assertNotEqual(none_paths[0], repeated_none_paths[0])
            self.assertEqual(none_paths[0].read_text(), "none stderr")
            self.assertEqual(none_paths[1].read_text(), "none stdout")
            self.assertTrue(all(path.name.startswith("nim.bootstrap-") for path in all_paths))

    def test_custom_script_forwards_snapshot_mode_to_failed_artifacts(self) -> None:
        completed = ah_bench.subprocess.CompletedProcess(
            args=[], returncode=17, stdout=b"script stdout", stderr=b"script stderr",
        )
        config = ah_bench.BenchConfig(
            name="sandbox-agentharborfs-fuse",
            description="test",
            fs_snapshots="agentharborfs-fuse",
        )
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            script = root / "workload.sh"
            script.write_text("#!/usr/bin/env bash\nexit 17\n", encoding="utf-8")
            with (
                patch.object(ah_bench.subprocess, "run", return_value=completed),
                patch.object(ah_bench, "_find_daemon_socket", return_value=None),
                patch.object(ah_bench, "check_workspace_clean", return_value=None),
                patch.object(ah_bench, "save_failed_run_logs") as save_logs,
            ):
                result = ah_bench.run_custom_script(
                    script,
                    root,
                    config,
                    Path("/fake/ah"),
                    root / "work",
                    snapshot_mode="taken",
                )

        self.log(
            f"result={result!r}\n"
            f"save_call={save_logs.call_args!r}"
        )
        self.assertEqual(result.exit_code, 17, self.failure_hint())
        save_logs.assert_called_once_with(
            root.name,
            config.name,
            "script stdout",
            "script stderr",
            snapshot_mode="taken",
        )

    def test_custom_script_vanilla_failure_saves_failed_artifacts(self) -> None:
        completed = ah_bench.subprocess.CompletedProcess(
            args=[], returncode=17, stdout=b"script stdout", stderr=b"boom: fatal error",
        )
        config = ah_bench.BenchConfig(
            name="vanilla-worktree",
            description="test",
            fs_snapshots=None,
        )
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            script = root / "workload.sh"
            script.write_text("#!/usr/bin/env bash\nexit 17\n", encoding="utf-8")
            with (
                patch.object(ah_bench.subprocess, "run", return_value=completed),
                patch.object(
                    ah_bench, "create_vanilla_worktree", return_value=root / "wt",
                ),
                patch.object(ah_bench, "remove_vanilla_worktree", return_value=None),
                patch.object(ah_bench, "save_failed_run_logs") as save_logs,
            ):
                result = ah_bench.run_custom_script(
                    script,
                    root,
                    config,
                    Path("/fake/ah"),
                    root / "work",
                    snapshot_mode="none",
                )

        self.log(
            f"result={result!r}\n"
            f"save_call={save_logs.call_args!r}"
        )
        self.assertEqual(result.exit_code, 17, self.failure_hint())
        save_logs.assert_called_once_with(
            root.name,
            "vanilla",
            "script stdout",
            "boom: fatal error",
            snapshot_mode="none",
        )


if __name__ == "__main__":
    unittest.main()
