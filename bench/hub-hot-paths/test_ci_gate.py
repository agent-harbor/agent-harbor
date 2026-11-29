#!/usr/bin/env python3
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests of the hub hot-path CI gate (ci_gate.py)."""

from __future__ import annotations

import fcntl
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import ci_gate  # noqa: E402


def report(**paths: tuple[float, ...]) -> dict:
    """Paths as (p99_ms, count[, errors[, incomplete[, timed_out]]])."""
    rows = []
    for name, values in paths.items():
        p99, count, *rest = values
        errors, incomplete, timed_out = (list(rest) + [0, 0, 0])[:3]
        rows.append(
            {
                "name": name,
                "p99_ms": p99,
                "count": count,
                "errors": errors,
                "incomplete": incomplete,
                "timed_out": timed_out,
            }
        )
    return {"workload": {"scale": 0.05}, "paths": rows}


class SummarizeTests(unittest.TestCase):
    def test_median_of_repeats_and_smallest_count(self) -> None:
        summary = ci_gate.summarize(
            [report(append=(4.0, 900)), report(append=(40.0, 800)), report(append=(5.0, 1000))]
        )
        self.assertEqual(summary["append"].p99_ms, 5.0, "one noisy run does not move the median")
        self.assertEqual(summary["append"].samples, 800)

    def test_a_path_missing_from_a_repeat_is_thin(self) -> None:
        summary = ci_gate.summarize([report(inbox=(3.0, 500)), report()])
        self.assertEqual(summary["inbox"].samples, 0)


class CompareTests(unittest.TestCase):
    def verdict(self, current: dict, baseline: dict) -> str:
        (v,) = ci_gate.compare(ci_gate.summarize([current]), baseline)
        return v.status

    def test_regression_over_threshold_and_floor_fails(self) -> None:
        status = self.verdict(report(inbox=(20.0, 500)), {"inbox": {"p99_ms": 10.0}})
        self.assertEqual(status, "REGRESSED")

    def test_within_threshold_passes(self) -> None:
        self.assertEqual(self.verdict(report(inbox=(12.4, 500)), {"inbox": {"p99_ms": 10.0}}), "ok")

    def test_sub_floor_change_passes_even_when_relative_change_is_large(self) -> None:
        self.assertEqual(self.verdict(report(append=(0.9, 5000)), {"append": {"p99_ms": 0.3}}), "ok")

    def test_thin_paths_are_not_gated(self) -> None:
        self.assertEqual(self.verdict(report(inbox=(90.0, 10)), {"inbox": {"p99_ms": 10.0}}), "thin")

    def test_errors_of_a_thin_path_are_not_gated(self) -> None:
        # 20 requests that all hit the client timeout: too few to gate.
        self.assertEqual(self.verdict(report(sidebar=(60000.0, 20, 20)), {}), "thin")

    def test_errors_fail(self) -> None:
        self.assertEqual(self.verdict(report(inbox=(1.0, 500, 50)), {"inbox": {"p99_ms": 1.0}}), "ERRORS")

    def test_more_incomplete_requests_than_the_baseline_fail(self) -> None:
        base = {"inbox": {"p99_ms": 1.0, "incomplete_per_run": 2.0}}
        self.assertEqual(self.verdict(report(inbox=(1.0, 500, 0, 4)), base), "INCOMPLETE")
        self.assertEqual(self.verdict(report(inbox=(1.0, 500, 0, 2)), base), "ok", "as many as the baseline")
        old = {"inbox": {"p99_ms": 1.0}}
        self.assertEqual(self.verdict(report(inbox=(1.0, 500, 0, 2)), old), "INCOMPLETE", "an old baseline had none")

    def test_a_rise_within_max_one_or_ten_percent_is_jitter(self) -> None:
        small = {"inbox": {"p99_ms": 1.0, "incomplete_per_run": 2.0}}
        self.assertEqual(self.verdict(report(inbox=(1.0, 500, 0, 3)), small), "ok", "+1 on a small count")
        large = {"inbox": {"p99_ms": 1.0, "incomplete_per_run": 40.0}}
        self.assertEqual(self.verdict(report(inbox=(1.0, 500, 0, 44)), large), "ok", "+10 % on a large count")
        self.assertEqual(self.verdict(report(inbox=(1.0, 500, 0, 45)), large), "INCOMPLETE", "over 10 %")
        none = {"inbox": {"p99_ms": 1.0, "incomplete_per_run": 0.0}}
        self.assertEqual(self.verdict(report(inbox=(1.0, 500, 0, 1)), none), "ok", "a single stray one")
        self.assertEqual(self.verdict(report(inbox=(1.0, 500, 0, 2)), none), "INCOMPLETE")

    def test_improvements_never_fail(self) -> None:
        base = {"inbox": {"p99_ms": 100.0, "incomplete_per_run": 5.0}}
        self.assertEqual(self.verdict(report(inbox=(100.0, 500, 0, 1)), base), "improved", "fewer incomplete")
        self.assertEqual(self.verdict(report(inbox=(50.0, 500, 0, 5)), base), "improved", "a lower p99")
        self.assertEqual(self.verdict(report(inbox=(95.0, 500, 0, 5)), base), "ok", "within the threshold")

    def test_incomplete_requests_are_compared_per_run(self) -> None:
        summary = ci_gate.summarize([report(inbox=(1.0, 500, 0, 1)), report(inbox=(1.0, 500, 0, 2))])
        self.assertEqual(summary["inbox"].incomplete, 3)
        self.assertEqual(summary["inbox"].incomplete_per_run, 1.5)
        (v,) = ci_gate.compare(summary, {"inbox": {"p99_ms": 1.0, "incomplete_per_run": 1.5}})
        self.assertEqual(v.status, "ok")

    def test_timed_out_requests_are_not_errors_and_fail_only_on_a_rise(self) -> None:
        base = {"sidebar": {"p99_ms": 60000.0, "incomplete_per_run": 0.0, "timed_out_per_run": 78.0}}
        self.assertEqual(self.verdict(report(sidebar=(60000.0, 100, 0, 0, 78)), base), "ok")
        self.assertEqual(self.verdict(report(sidebar=(60000.0, 100, 0, 0, 85)), base), "ok", "within 10 %")
        self.assertEqual(self.verdict(report(sidebar=(60000.0, 100, 0, 0, 86)), base), "TIMED_OUT")
        self.assertEqual(self.verdict(report(sidebar=(60000.0, 100, 0, 0, 40)), base), "improved")
        old = {"sidebar": {"p99_ms": 60000.0, "incomplete_per_run": 0.0}}
        self.assertEqual(
            self.verdict(report(sidebar=(60000.0, 100, 0, 0, 2)), old), "TIMED_OUT", "an old baseline had none"
        )

    def test_timed_out_requests_are_compared_per_run(self) -> None:
        summary = ci_gate.summarize([report(x=(1.0, 500, 0, 0, 3)), report(x=(1.0, 500, 0, 0, 5))])
        self.assertEqual(summary["x"].timed_out_per_run, 4.0)

    def test_a_new_path_with_incomplete_requests_passes(self) -> None:
        self.assertEqual(self.verdict(report(fanout=(1.0, 500, 0, 2)), {}), "new")

    def test_a_new_path_passes(self) -> None:
        self.assertEqual(self.verdict(report(fanout=(3.0, 500)), {}), "new")


class MainTests(unittest.TestCase):
    def run_gate(self, directory: Path, rep: dict, *extra: str) -> int:
        path = directory / f"report-{len(list(directory.glob('report-*')))}.json"
        path.write_text(json.dumps(rep))
        return ci_gate.main(
            [
                "--baseline-dir",
                str(directory / "baselines"),
                "--host",
                "ci-1",
                "--commit",
                "abc",
                "--mode",
                "enforce",
                *extra,
                str(path),
            ]
        )

    def test_first_run_stores_the_baseline_then_gates_against_it(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            self.assertEqual(self.run_gate(d, report(inbox=(10.0, 500))), 0)
            stored = json.loads((d / "baselines" / "ci-1.json").read_text())
            self.assertEqual(stored["paths"]["inbox"]["p99_ms"], 10.0)
            self.assertEqual(stored["commit"], "abc")
            self.assertEqual(self.run_gate(d, report(inbox=(11.0, 500))), 0)
            self.assertEqual(self.run_gate(d, report(inbox=(30.0, 500))), 1)
            # A failing run never replaces the baseline unless asked.
            stored = json.loads((d / "baselines" / "ci-1.json").read_text())
            self.assertEqual(stored["paths"]["inbox"]["p99_ms"], 10.0)

    def test_update_replaces_the_baseline(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            self.run_gate(d, report(inbox=(10.0, 500)))
            self.assertEqual(self.run_gate(d, report(inbox=(30.0, 500)), "--update"), 0)
            stored = json.loads((d / "baselines" / "ci-1.json").read_text())
            self.assertEqual(stored["paths"]["inbox"]["p99_ms"], 30.0)

    def test_a_first_run_with_errors_only_on_thin_paths_is_stored(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            self.assertEqual(self.run_gate(d, report(inbox=(10.0, 500), sidebar=(60000.0, 20, 20))), 0)
            self.assertTrue((d / "baselines" / "ci-1.json").exists())

    def test_a_first_run_with_timed_out_requests_is_stored_with_them(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            self.assertEqual(self.run_gate(d, report(sidebar=(60000.0, 100, 0, 0, 78))), 0)
            stored = json.loads((d / "baselines" / "ci-1.json").read_text())
            self.assertEqual(stored["paths"]["sidebar"]["timed_out_per_run"], 78.0)
            self.assertEqual(self.run_gate(d, report(sidebar=(60000.0, 100, 0, 0, 95))), 1, "more timed out")

    def test_a_first_run_with_errors_is_not_stored(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            self.assertEqual(self.run_gate(d, report(inbox=(1.0, 500, 100))), 1)
            self.assertFalse((d / "baselines" / "ci-1.json").exists())

    def test_a_first_run_with_incomplete_requests_is_stored_with_them(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            self.assertEqual(self.run_gate(d, report(inbox=(9000.0, 500, 0, 4))), 0)
            stored = json.loads((d / "baselines" / "ci-1.json").read_text())
            self.assertEqual(stored["paths"]["inbox"]["incomplete_per_run"], 4.0)
            self.assertEqual(self.run_gate(d, report(inbox=(9000.0, 500, 0, 5))), 0, "within max(1, 10 %)")
            self.assertEqual(self.run_gate(d, report(inbox=(9000.0, 500, 0, 6))), 1, "more incomplete")

    def test_the_baseline_follows_an_improvement_only_when_asked(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            self.run_gate(d, report(inbox=(9000.0, 500, 0, 4)))
            self.assertEqual(self.run_gate(d, report(inbox=(40.0, 500, 0, 0))), 0)
            stored = json.loads((d / "baselines" / "ci-1.json").read_text())
            self.assertEqual(stored["paths"]["inbox"]["incomplete_per_run"], 4.0, "a lucky run is not the reference")
            self.assertEqual(self.run_gate(d, report(inbox=(40.0, 500, 0, 0)), "--update"), 0)
            stored = json.loads((d / "baselines" / "ci-1.json").read_text())
            self.assertEqual(stored["paths"]["inbox"]["incomplete_per_run"], 0.0)


class WorkloadTests(unittest.TestCase):
    def run_gate(self, directory: Path, rep: dict, *extra: str) -> int:
        path = directory / f"report-{len(list(directory.glob('report-*')))}.json"
        path.write_text(json.dumps(rep))
        return ci_gate.main(
            ["--baseline-dir", str(directory / "b"), "--host", "h", "--mode", "enforce", *extra, str(path)]
        )

    def shaped(self, shape: str, p99: float) -> dict:
        rep = report(inbox=(p99, 500))
        rep["workload"] = {"scale": 0.05, "upload_shape": shape}
        return rep

    def test_a_run_of_another_workload_is_not_gated_nor_stored(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            self.assertEqual(self.run_gate(d, self.shaped("in-vm", 10.0)), 0)
            # A daemon-shaped run at 3x the in-vm p99 is not a regression of it.
            self.assertEqual(self.run_gate(d, self.shaped("daemon", 30.0)), 0)
            stored = json.loads((d / "b" / "h.json").read_text())
            self.assertEqual(stored["workload"]["upload_shape"], "in-vm", "not stored without --update")
            self.assertEqual(self.run_gate(d, self.shaped("daemon", 30.0), "--update"), 0)
            self.assertEqual(self.run_gate(d, self.shaped("daemon", 90.0)), 1, "gated again on the new baseline")

    def test_workload_changes_name_each_key(self) -> None:
        changes = ci_gate.workload_changes({"workload": {"scale": 0.05}}, {"scale": 0.05, "upload_shape": "daemon"})
        self.assertEqual(changes, ["upload_shape: - -> daemon"])
        self.assertEqual(ci_gate.workload_changes(None, {"scale": 0.05}), [])
        self.assertEqual(ci_gate.workload_changes({"workload": {"scale": 0.05}}, {"scale": 0.05}), [])


class CpuPolicyTests(unittest.TestCase):
    def fake_sysfs(self, root: Path, governor: str = "performance", no_turbo: str = "1", cpus: int = 2) -> Path:
        for i in range(cpus):
            freq = root / f"cpu{i}" / "cpufreq"
            freq.mkdir(parents=True)
            (freq / "scaling_driver").write_text("intel_pstate\n")
            (freq / "scaling_governor").write_text(f"{governor}\n")
            (freq / "energy_performance_preference").write_text("performance\n")
            (freq / "scaling_min_freq").write_text("800000\n")
            (freq / "scaling_max_freq").write_text("2900000\n")
            (freq / "scaling_cur_freq").write_text(f"{2899000 + i}\n")
        (root / "intel_pstate").mkdir()
        (root / "intel_pstate" / "no_turbo").write_text(f"{no_turbo}\n")
        return root

    def test_snapshot_reads_the_policy(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            policy = ci_gate.snapshot_cpu_policy(self.fake_sysfs(Path(tmp)))
        self.assertEqual(policy["governor"], "performance")
        self.assertEqual(policy["turbo"], "off")
        self.assertEqual(policy["max_khz"], "2900000")
        self.assertEqual(policy["cur_khz"], {"min": 2899000, "max": 2899001})

    def test_mixed_governors_are_listed(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = self.fake_sysfs(Path(tmp))
            (root / "cpu1" / "cpufreq" / "scaling_governor").write_text("powersave\n")
            self.assertEqual(ci_gate.snapshot_cpu_policy(root)["governor"], "performance,powersave")

    def gate(self, d: Path, policy: dict, p99: float, *extra: str) -> int:
        rep = report(inbox=(p99, 500))
        path = d / f"report-{len(list(d.glob('report-*')))}.json"
        path.write_text(json.dumps(rep))
        pol = d / "cpu.json"
        pol.write_text(json.dumps(policy))
        return ci_gate.main(
            ["--baseline-dir", str(d / "b"), "--host", "h", "--mode", "enforce", "--cpu-policy", str(pol), *extra]
            + [str(path)]
        )

    def test_a_run_under_another_cpu_policy_is_not_gated_nor_stored(self) -> None:
        fixed = {"driver": "intel_pstate", "governor": "performance", "turbo": "off", "max_khz": "2900000"}
        loose = dict(fixed, governor="powersave", turbo="on", cur_khz={"min": 1, "max": 2})
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            self.assertEqual(self.gate(d, fixed, 10.0), 0)
            self.assertEqual(self.gate(d, loose, 30.0), 0, "different clocks: not a regression")
            stored = json.loads((d / "b" / "h.json").read_text())
            self.assertEqual(stored["cpu_policy"]["governor"], "performance")
            self.assertEqual(self.gate(d, dict(fixed, cur_khz={"min": 5, "max": 6}), 30.0), 1, "cur_khz isn't compared")

    def test_cpu_policy_changes_name_each_key(self) -> None:
        changes = ci_gate.cpu_policy_changes(
            {"cpu_policy": {"governor": "performance", "turbo": "off"}}, {"governor": "powersave", "turbo": "off"}
        )
        self.assertEqual(changes, ["cpu.governor: performance -> powersave"])
        self.assertEqual(ci_gate.cpu_policy_changes({"paths": {}}, {"governor": "x"}), [], "an older baseline")

    def test_snapshot_command_writes_json(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = self.fake_sysfs(Path(tmp) / "sys")
            out = Path(tmp) / "cpu.json"
            env_before = os.environ.get("AH_HUB_PERF_SYSFS_CPU")
            os.environ["AH_HUB_PERF_SYSFS_CPU"] = str(root)
            try:
                self.assertEqual(ci_gate.main(["snapshot-cpu-policy", str(out)]), 0)
            finally:
                if env_before is None:
                    del os.environ["AH_HUB_PERF_SYSFS_CPU"]
                else:
                    os.environ["AH_HUB_PERF_SYSFS_CPU"] = env_before
            self.assertEqual(json.loads(out.read_text())["turbo"], "off")


class ReportOnlyTests(unittest.TestCase):
    def gate(self, directory: Path, rep: dict, *extra: str) -> int:
        path = directory / f"report-{len(list(directory.glob('report-*')))}.json"
        path.write_text(json.dumps(rep))
        return ci_gate.main(["--baseline-dir", str(directory / "b"), "--host", "h", *extra, str(path)])

    def test_report_mode_is_the_default_and_never_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            self.assertEqual(self.gate(d, report(inbox=(10.0, 500))), 0)
            self.assertEqual(self.gate(d, report(inbox=(30.0, 500))), 0, "a regression is reported, not failed")
            self.assertEqual(self.gate(d, report(inbox=(30.0, 500))), 0)
            self.assertEqual(self.gate(d, report(inbox=(30.0, 500)), "--mode", "enforce"), 1)
            stored = json.loads((d / "b" / "h.json").read_text())
            self.assertEqual(stored["paths"]["inbox"]["p99_ms"], 10.0, "a regressed run is never stored")

    def test_summary_carries_the_table_and_the_verdict(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            summary = d / "summary.md"
            self.gate(d, report(inbox=(10.0, 500)))
            self.gate(d, report(inbox=(30.0, 500)), "--summary", str(summary))
            text = summary.read_text()
            self.assertIn("report mode", text)
            self.assertIn("| inbox | 10.00 ms | 30.00 ms | 3.00 | 0 | 0 | REGRESSED |", text)

    def test_the_table_shows_the_baselines_incomplete_count(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            summary = d / "summary.md"
            self.gate(d, report(inbox=(10.0, 500, 0, 4)))
            self.gate(d, report(inbox=(10.0, 500, 0, 1)), "--summary", str(summary))
            self.assertIn("| inbox | 10.00 ms | 10.00 ms | 1.00 | 1 (was 4) | 0 | improved |", summary.read_text())


SLOT_SCRIPT = Path(__file__).resolve().parent / "bench-slot.sh"


class BenchSlotTests(unittest.TestCase):
    """bench-slot.sh: the shared hub-bench lock and slot (/run/hub-perf-bench)."""

    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)
        (self.dir / "bench.lock").touch()
        (self.dir / "slot").touch()

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def run_slot(self, *args: str, command: str = "cat slot > seen", timeout: float = 30) -> subprocess.CompletedProcess:
        env = dict(os.environ, AH_HUB_PERF_BENCH_DIR=str(self.dir))
        return subprocess.run(
            ["bash", str(SLOT_SCRIPT), "--owner", "ci:test", "--what", "gate", *args, "--", "bash", "-c", command],
            cwd=self.dir,
            env=env,
            capture_output=True,
            text=True,
            timeout=timeout,
        )

    def test_claims_the_empty_slot_and_empties_it_after(self) -> None:
        result = self.run_slot()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue((self.dir / "seen").read_text().startswith("owner=ci:test start="))
        self.assertIn("what=gate", (self.dir / "seen").read_text())
        self.assertEqual((self.dir / "slot").read_text(), "", "released at the end")

    def test_holds_the_lock_exclusive_while_it_runs(self) -> None:
        probe = (
            "python3 -c 'import fcntl,sys; f=open(\"bench.lock\"); "
            "fcntl.flock(f, fcntl.LOCK_SH | fcntl.LOCK_NB)' 2>/dev/null && echo free > seen || echo held > seen"
        )
        self.assertEqual(self.run_slot(command=probe).returncode, 0)
        self.assertEqual((self.dir / "seen").read_text().strip(), "held")

    def test_gives_up_on_a_foreign_claim_and_leaves_it(self) -> None:
        claim = "owner=hand@xps start=x expected_end=y what=bench\n"
        (self.dir / "slot").write_text(claim)
        result = self.run_slot("--wait-secs", "5")
        self.assertEqual(result.returncode, 75)
        self.assertIn("owner=hand@xps", result.stderr)
        self.assertFalse((self.dir / "seen").exists(), "the command never ran")
        self.assertEqual((self.dir / "slot").read_text(), claim, "another owner's claim is left alone")

    def test_runs_when_the_slot_is_already_its_own(self) -> None:
        (self.dir / "slot").write_text("owner=ci:test start=x expected_end=y what=gate\n")
        self.assertEqual(self.run_slot("--wait-secs", "5").returncode, 0)

    def test_waits_for_another_measurement_holding_the_lock(self) -> None:
        with open(self.dir / "bench.lock") as held:
            fcntl.flock(held, fcntl.LOCK_EX)
            result = self.run_slot("--wait-secs", "2")
        self.assertEqual(result.returncode, 75)
        self.assertFalse((self.dir / "seen").exists())
        self.assertEqual((self.dir / "slot").read_text(), "", "its claim is released when it gives up")

    def test_a_shared_holder_claims_no_slot(self) -> None:
        result = self.run_slot("--shared", command="cat slot > seen")
        self.assertEqual(result.returncode, 0)
        self.assertEqual((self.dir / "seen").read_text(), "")

    def test_without_the_lock_file_the_command_just_runs(self) -> None:
        (self.dir / "bench.lock").unlink()
        self.assertEqual(self.run_slot(command="echo ran > seen").returncode, 0)
        self.assertEqual((self.dir / "seen").read_text().strip(), "ran")


if __name__ == "__main__":
    unittest.main()
