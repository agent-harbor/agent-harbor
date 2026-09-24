#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Tests for ``bench/escape_census.py`` -- the census/shim-log join.

The join is the whole instrument: a key that folds wrongly turns every
classified object into an "escape" (or hides real escapes as classified),
and the verdict inverts without any arithmetic check noticing.  So the
cases below pin the key, each cause, and the one attribution rule whose
absence would launder the traffic the census exists to find.
"""

from __future__ import annotations

import sys
import tempfile
import unittest
import uuid
from contextlib import ExitStack, redirect_stderr, redirect_stdout
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import escape_census as ec  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parents[1]

BRANCH = "\\branches\\ac01f66500000000"


class LoggedTestCase(unittest.TestCase):
    """One durable log per test, minimal console output (repo test policy)."""

    def setUp(self) -> None:
        log_dir = REPO_ROOT / "target" / "test-logs" / "bench-escape-census"
        log_dir.mkdir(parents=True, exist_ok=True)
        self.log_path = log_dir / f"{self._testMethodName}-{uuid.uuid4().hex}.log"
        self._log_file = self.log_path.open("w", encoding="utf-8", buffering=1)
        self._capture = ExitStack()
        self._capture.enter_context(redirect_stdout(self._log_file))
        self._capture.enter_context(redirect_stderr(self._log_file))

    def tearDown(self) -> None:
        result = self._outcome.result
        failed = any(
            error
            for test, error in result.errors + result.failures
            if test is self or getattr(test, "test_case", None) is self
        )
        self._capture.close()
        self._log_file.close()
        if failed:
            print(f"ESCAPE_CENSUS_TEST_LOG log={self.log_path} size={self.log_path.stat().st_size}")


def census_text(rows: list[tuple[int, int, int, int, str, str]], processes: dict[int, tuple[str, str]]) -> str:
    lines = [
        "# agentharborfs-winfsp-host escape census",
        "census_seq=3",
        "census_dropped_ops=0",
        "census_dropped_paths=0",
    ]
    for pid, (ppid, image) in sorted(processes.items()):
        lines.append(f"census_pid_image={pid}\t{ppid}\t{image}")
    lines.append("census_total_open=0")
    lines.append("# rows")
    for total, pt, ov, pid, per_op, path in rows:
        lines.append(f"{total}\t{pt}\t{ov}\t{pid}\t{per_op}\t{path}")
    return "\n".join(lines) + "\n"


def shim_line(pid: int, body: str) -> str:
    return f"[agentharborfs-interpose-shim] ts=00:00:00.000 ft=1 pid={pid} tid=7 {body}\n"


class DriveRelativeKeyTests(LoggedTestCase):
    def test_every_spelling_of_one_object_folds_to_one_key(self) -> None:
        expected = "\\blocksense-dev-deps\\mingw-gcc\\bin\\gcc.exe"
        for spelling in [
            BRANCH + "\\blocksense-dev-deps\\mingw-gcc\\bin\\gcc.exe",
            "D:\\blocksense-dev-deps\\mingw-gcc\\bin\\gcc.exe",
            "d:\\Blocksense-Dev-Deps\\MinGW-gcc\\bin\\GCC.EXE",
            "\\??\\D:\\blocksense-dev-deps\\mingw-gcc\\bin\\gcc.exe",
            "\\\\?\\D:\\blocksense-dev-deps\\mingw-gcc\\bin\\gcc.exe",
            "D:/blocksense-dev-deps/mingw-gcc/bin/gcc.exe",
            # A trailing separator names the same object; the adapter never
            # reports one, callers probing a directory often pass one.
            "\\??\\D:\\blocksense-dev-deps\\mingw-gcc\\bin\\gcc.exe\\",
            BRANCH + "\\blocksense-dev-deps\\mingw-gcc\\bin\\gcc.exe\\",
        ]:
            self.assertEqual(ec.drive_relative_key(spelling), expected, spelling)

    def test_spellings_without_a_drive_relative_tail_are_refused(self) -> None:
        for spelling in ["-", "", "   ", "foo.c", "subdir\\foo.c", "D:foo.c", "\\\\server\\share\\foo.c"]:
            self.assertIsNone(ec.drive_relative_key(spelling), spelling)

    def test_roots_fold_to_a_single_key(self) -> None:
        self.assertEqual(ec.drive_relative_key("\\branches\\abc"), "\\")
        self.assertEqual(ec.drive_relative_key("D:\\"), "\\")
        self.assertEqual(ec.drive_relative_key("D:"), "\\")

    def test_host_side_image_paths_into_the_mount_fold_like_the_sandbox_side(self) -> None:
        host_view = "C:\\ah-bench-mnt\\x" + BRANCH + "\\tools\\gcc.exe"
        self.assertEqual(ec.image_key(host_view), ec.image_key("D:\\Tools\\GCC.exe"))


class ClassificationTests(LoggedTestCase):
    """One scenario, every cause, built so each row can land in exactly one."""

    BASH, GCC, CONHOST, DEFENDER, LAUNCHER = 100, 200, 300, 400, 50

    def _build(self) -> tuple[ec.Census, ec.ShimInventory]:
        tmp = Path(tempfile.mkdtemp(prefix="escape-census-test-"))
        rows = [
            # bash stat'd gcc.exe while searching PATH (file hook) AND the
            # kernel opened it as gcc's image in bash's context.
            (5, 5, 0, self.BASH, "open=5", BRANCH + "\\tools\\gcc.exe"),
            # bash read a header it classified.
            (3, 3, 0, self.BASH, "open=3", BRANCH + "\\tools\\include\\stdio.h"),
            # gcc (shimmed) mapped a DLL its shim never named.
            (4, 4, 0, self.GCC, "open=4", BRANCH + "\\tools\\libwinpthread-1.dll"),
            # gcc touched a spec file its shim never named: the coverage gap.
            (2, 2, 0, self.GCC, "open=2", BRANCH + "\\tools\\specs"),
            # conhost has no shim but descends from gcc.
            (1, 1, 0, self.CONHOST, "open=1", BRANCH + "\\tools\\x.nls"),
            # Defender is not in the tree at all.
            (7, 7, 0, self.DEFENDER, "open=7", BRANCH + "\\tools\\gcc.exe"),
            # Handle-scoped: named by some shim / by none.
            (9, 9, 0, 0, "read=9", BRANCH + "\\tools\\include\\stdio.h"),
            (6, 6, 0, 0, "read=6", BRANCH + "\\tools\\lonely.bin"),
            # Page-ins of a spawned image: an escape even though bash stat'd it.
            (8, 8, 0, 0, "read=8", BRANCH + "\\tools\\gcc.exe"),
            # gcc's shim canonicalized \tools\sub\deep.h with GetLongPathNameW:
            # its unlogged open of the parent directory is classifier I/O --
            # in gcc only, not in bash, which canonicalized nothing there.
            (11, 11, 0, self.GCC, "open=11", BRANCH + "\\tools\\sub"),
            (4, 4, 0, self.BASH, "open=4", BRANCH + "\\tools\\sub"),
            (13, 13, 0, 0, "read_directory=13", BRANCH + "\\tools\\sub"),
            # Adapter plumbing.
            (1, 0, 1, self.LAUNCHER, "open=1", "\\.agentharborfs\\control"),
        ]
        processes = {
            self.BASH: (str(self.LAUNCHER), "C:\\msys64\\usr\\bin\\bash.exe"),
            self.GCC: (str(self.BASH), "C:\\mnt" + BRANCH + "\\tools\\gcc.exe"),
            self.CONHOST: (str(self.GCC), "C:\\Windows\\System32\\conhost.exe"),
            self.DEFENDER: ("?", "<open-failed:5>"),
            self.LAUNCHER: ("1", "D:\\ah\\ah.exe"),
        }
        census_path = tmp / "census.tsv"
        census_path.write_text(census_text(rows, processes), encoding="utf-8")
        logs = tmp / "logs"
        logs.mkdir()
        (logs / f"agentharborfs-shim-bash-{self.BASH}.log").write_text(
            shim_line(self.BASH, f"dll-loaded pid={self.BASH} ppid={self.LAUNCHER} exe=C:\\msys64\\usr\\bin\\bash.exe cmdline=\"bash\"")
            + shim_line(self.BASH, f"device-map status pid={self.BASH} status=bound")
            + shim_line(self.BASH, "hook=NtQueryAttributesFile raw=\\??\\D:\\tools\\gcc.exe resolved=D:\\tools\\gcc.exe req=passthrough outcome=ok")
            + shim_line(self.BASH, "hook=NtCreateFile raw=\\??\\D:\\tools\\include\\stdio.h resolved=- req=passthrough outcome=ok"),
            encoding="utf-8",
        )
        (logs / f"agentharborfs-shim-gcc-{self.GCC}.log").write_text(
            shim_line(self.GCC, f"dll-loaded pid={self.GCC} ppid={self.BASH} exe=D:\\tools\\gcc.exe cmdline=\"gcc\"")
            + shim_line(self.GCC, "hook=shim:GetLongPathNameW raw=D:\\tools\\sub\\deep.h resolved=- req=canonicalize outcome=error:0")
            + shim_line(self.GCC, "hook=NtCreateFile raw=\\??\\D:\\tools\\other.h resolved=D:\\tools\\other.h req=passthrough outcome=ok"),
            encoding="utf-8",
        )
        return ec.parse_census(census_path), ec.harvest_shim_logs(logs)

    def test_every_cause_is_attributed_and_the_causes_partition_the_total(self) -> None:
        census, inv = self._build()
        dec = ec.decompose(census, inv)
        got = {c: dec.by_cause[c]["ops"] for c in ec.CAUSES if dec.by_cause[c]["ops"]}
        print(got)
        self.assertEqual(
            got,
            {
                ec.CLASSIFIED: 3,
                ec.SPAWN_IMAGE: 5,
                ec.LOADER_IMAGE: 4,
                ec.SHIMMED_OTHER: 6,
                ec.SHIM_INTERNAL: 11,
                ec.HANDLE_SHIM_INTERNAL: 13,
                ec.UNSHIMMED_IN_TREE: 1,
                ec.UNSHIMMED_OUTSIDE: 7,
                ec.HANDLE_NAMED: 9,
                ec.HANDLE_UNNAMED: 6,
                ec.HANDLE_SPAWN_IMAGE: 8,
                ec.NON_BRANCH: 1,
            },
        )
        self.assertEqual(sum(got.values()), dec.total_ops)

    def test_a_classified_stat_does_not_launder_the_kernels_image_open(self) -> None:
        """bash named gcc.exe through a FILE hook, yet the row must count as
        a spawn: the kernel's image open of gcc is attributed to bash too,
        and crediting the row as classified would hide it."""
        census, inv = self._build()
        # Precondition: the file hook really did name it in bash.
        self.assertTrue(inv.hooks_by_object.get((self.BASH, "\\tools\\gcc.exe")))
        dec = ec.decompose(census, inv)
        spawned = [r.path for r in dec.rows_by_cause[ec.SPAWN_IMAGE]]
        self.assertEqual(spawned, [BRANCH + "\\tools\\gcc.exe"])

    def test_device_map_binding_is_harvested_per_process(self) -> None:
        _, inv = self._build()
        self.assertEqual(inv.processes[self.BASH].device_map, "bound")
        self.assertIsNone(inv.processes[self.GCC].device_map)
        self.assertEqual(inv.processes[self.GCC].ppid, self.BASH)

    def test_bind_status_is_counted_per_instance_when_pids_are_reused(self) -> None:
        """Windows reuses pids within a build: an unbound MSYS2 `true.exe`
        and a later bound `gcc.exe` can share one.  A per-pid tally lets the
        second overwrite the first and hides the unbound process."""
        logs = Path(tempfile.mkdtemp(prefix="escape-census-reuse-"))
        (logs / "agentharborfs-shim-true.exe-77.log").write_text(
            shim_line(77, "device-map status pid=77 status=not-configured"), encoding="utf-8"
        )
        (logs / "agentharborfs-shim-gcc.exe-77.log").write_text(
            shim_line(77, "device-map status pid=77 status=bound"), encoding="utf-8"
        )
        inv = ec.harvest_shim_logs(logs)
        self.assertEqual(len(inv.processes), 1)
        self.assertEqual(
            sorted(status for _, _, status in inv.bind_instances), ["bound", "not-configured"]
        )

    def test_short_name_lookups_attribute_only_when_they_went_through_the_drive(self) -> None:
        """Since 2026-09-24 the classifier logs one ``shim:short-name-lookup``
        line per 8.3 lookup, with ``raw`` = the spelling it opened.  Through
        the host volume's GUID name it cannot have reached the adapter and
        must attribute nothing; through the drive letter it may have, and
        its parents are the shim's own I/O like the old
        ``shim:GetLongPathNameW`` walk."""
        logs = Path(tempfile.mkdtemp(prefix="escape-census-lookup-"))
        (logs / "agentharborfs-shim-gcc.exe-91.log").write_text(
            shim_line(91, "hook=shim:short-name-lookup raw=\\\\?\\Volume{5a3c}\\tools\\AGENT-~1 resolved=agent-harbor|AGENT-~1 req=lookup outcome=ok")
            + shim_line(91, "hook=shim:short-name-lookup raw=\\\\?\\D:\\ws\\sub\\LONGFI~1.TXT resolved=- req=lookup outcome=error:2"),
            encoding="utf-8",
        )
        inv = ec.harvest_shim_logs(logs)
        self.assertEqual(inv.canon_ancestors[91], {"\\", "\\ws", "\\ws\\sub"})
        self.assertFalse(inv.named_anywhere, "a classifier lookup is not a hook naming an object")

    def test_the_report_names_the_escape_total(self) -> None:
        census, inv = self._build()
        report = ec.render_report(census, inv, ec.decompose(census, inv), None, 5)
        print(report)
        # SPAWN 5 + HANDLE_SPAWN 8 + SHIMMED_IMAGE 4 + SHIMMED_OTHER 6 + IN_TREE 1
        # + HANDLE_UNNAMED 6
        self.assertRegex(report, r"never entered a hook \(escapes\)\s+30\b")
        # SHIM_INTERNAL 11 + HANDLE_SHIM_INTERNAL 13
        self.assertRegex(report, r"shim self-inflicted \(own I/O\)\s+24\b")


if __name__ == "__main__":
    unittest.main()
