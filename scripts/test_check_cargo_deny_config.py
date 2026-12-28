#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for check_cargo_deny_config.py.

The repository's deny.toml is only held to the rules, without a date: nothing
here depends on what it lists, so renewing, accepting or removing an entry
needs no change to these tests. Dates, warnings, the snapshot's age and each
rule are shown on small configurations.
"""

from __future__ import annotations

import copy
import datetime
import io
import json
import shutil
import sys
import tempfile
import tomllib
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import check_cargo_deny_config as check  # noqa: E402

BEFORE = datetime.date(2026, 12, 22)
EXPIRY = datetime.date(2027, 2, 15)  # the date in BASELINE_REASON
WARN_FROM = datetime.date(2027, 1, 16)  # 30 days before EXPIRY
AFTER = datetime.date(2027, 2, 16)
OWN = "a reason of its own; review by 2027-01-31"
DB_REV = "0" * 40
OLD = frozenset({"RUSTSEC-2098-0001", "RUSTSEC-2098-0002", "RUSTSEC-2098-0003"})


def entry(ident: str, reason: str) -> dict:
    return {"id": ident, "reason": reason}


def baseline(ident: str) -> dict:
    return entry(ident, check.BASELINE_REASON)


def config(*entries: object) -> dict:
    cfg = copy.deepcopy(check.SETTINGS)
    cfg["advisories"]["ignore"] = list(entries)
    return cfg


def problems(cfg: dict, today: datetime.date | None = BEFORE) -> list[str]:
    """The problems of a configuration whose frozen baseline is what it lists."""
    ids = {e["id"] for e in cfg["advisories"]["ignore"] if isinstance(e, dict) and e.get("reason") == check.BASELINE_REASON}
    return check.problems(cfg, today, frozenset(ids))


class RepositoryConfig(unittest.TestCase):
    def test_the_repository_config_keeps_the_rules(self) -> None:
        text = (check.ROOT / "deny.toml").read_text(encoding="utf-8")
        self.assertEqual(check.problems(tomllib.loads(text)), [])

    def test_flake_lock_names_the_pinned_database(self) -> None:
        self.assertRegex(check.locked_rev(check.ROOT / "flake.lock"), r"^[0-9a-f]{40}$")


class Command(unittest.TestCase):
    """The command, on a baseline of three entries and one entry of its own."""

    def setUp(self) -> None:
        self.dir = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.dir)
        self.lock = self.dir / "flake.lock"
        self.lock.write_text(json.dumps({"nodes": {"rustsec-advisory-db": {"locked": {"rev": DB_REV}}}}))
        lines = [f'{{ id = "{i}", reason = "{check.BASELINE_REASON}" }},' for i in sorted(OLD)]
        lines.append('{ id = "RUSTSEC-2099-0001", reason = "own; review by 2027-02-15" },')
        self.toml = self.dir / "deny.toml"
        self.toml.write_text(
            "[graph]\nall-features = true\n[advisories]\n"
            'db-path = "$AH_CARGO_DENY_DB_PATH"\ndb-urls = ["https://github.com/RustSec/advisory-db"]\n'
            'unmaintained = "all"\nunsound = "all"\nignore = [\n' + "\n".join(lines) + "\n]\n"
            '[bans]\nmultiple-versions = "allow"\n'
        )
        patch = mock.patch.object(check, "BASELINE", OLD)
        patch.start()
        self.addCleanup(patch.stop)

    def run_main(self, *args: str) -> tuple[int, str]:
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            rc = check.main(["--config", str(self.toml), "--flake-lock", str(self.lock), *args])
        self.last_out = out.getvalue()
        return rc, err.getvalue()

    def promote(self, today: datetime.date, db_date: datetime.date | None = None, rev: str = DB_REV) -> tuple[int, str]:
        return self.run_main(
            "--promotion", "--today", today.isoformat(), "--db-rev", rev, "--db-date", (db_date or today).isoformat()
        )

    def test_the_pre_commit_check_never_fails_on_a_date(self) -> None:
        self.assertEqual(self.run_main("--today", AFTER.isoformat()), (0, ""))
        self.assertIn("dates are checked at promotion", self.last_out)

    def test_the_command_passes_quietly_well_before_the_review_by_date(self) -> None:
        self.assertEqual(self.promote(BEFORE), (0, ""))
        self.assertEqual(self.promote(WARN_FROM - datetime.timedelta(days=1)), (0, ""))

    def test_the_command_warns_from_30_days_before_the_review_by_date(self) -> None:
        for today, days in ((WARN_FROM, 30), (EXPIRY, 0)):
            rc, err = self.promote(today)
            self.assertEqual(rc, 0)
            self.assertIn("WARNING: 4 ignored advisories", err)
            self.assertIn(f"2027-02-15 in {days} days", err)
            self.assertIn("RUSTSEC-2099-0001", err)

    def test_the_command_fails_after_the_review_by_date(self) -> None:
        rc, err = self.promote(AFTER)
        self.assertEqual(rc, 1)
        self.assertEqual(err.count("has passed"), 4)
        self.assertNotIn("WARNING", err)

    def test_the_command_logs_the_snapshot_it_used(self) -> None:
        self.assertEqual(self.promote(BEFORE, db_date=BEFORE - datetime.timedelta(days=3))[0], 0)
        self.assertIn(f"advisory-db: {DB_REV} of 2026-12-19 (3 days old)", self.last_out)

    def test_the_snapshot_warns_after_14_days_and_fails_after_45(self) -> None:
        for age, rc, words in (
            (-1, 1, "after today"),
            (0, 0, ""),
            (14, 0, ""),
            (15, 0, "WARNING: the advisory database snapshot of"),
            (45, 0, "45 days old; it fails after 45"),
            (46, 1, "46 days old (limit 45)"),
        ):
            with self.subTest(age=age):
                got_rc, err = self.promote(BEFORE, db_date=BEFORE - datetime.timedelta(days=age))
                self.assertEqual(got_rc, rc, err)
                if words:
                    self.assertIn(words, err)
                else:
                    self.assertEqual(err, "")

    def test_a_snapshot_other_than_the_locked_one_fails(self) -> None:
        rc, err = self.promote(BEFORE, rev="1" * 40)
        self.assertEqual(rc, 1)
        self.assertIn("reload the dev shell", err)

    def test_promotion_without_a_snapshot_fails(self) -> None:
        rc, err = self.run_main("--promotion", "--today", BEFORE.isoformat(), "--db-rev", "", "--db-date", "")
        self.assertEqual(rc, 1)
        self.assertIn("no advisory database snapshot", err)


class OfflineGate(unittest.TestCase):
    def test_the_gate_opens_the_pinned_database_without_fetching(self) -> None:
        # A gate that fetched would pass on a host with network and fail in a
        # step that declares none; the command line is what keeps it offline.
        script = (check.ROOT / "scripts" / "check-cargo-deny.sh").read_text(encoding="utf-8")
        command = script[script.index("GIT_CONFIG_COUNT=1") :]
        self.assertIn("cargo deny --all-features --locked check --disable-fetch advisories bans", command)
        self.assertIn("CARGO_NET_OFFLINE=true", command)
        self.assertIn('AH_CARGO_DENY_DB_PATH="$db"', command)
        self.assertIn("check_cargo_deny_config.py --promotion", script)


class Rules(unittest.TestCase):
    def assertProblem(self, cfg: dict, words: str, today: datetime.date | None = BEFORE) -> None:
        found = problems(cfg, today)
        self.assertTrue(any(words in problem for problem in found), found)

    def test_a_setting_other_than_the_fixed_ones_fails(self) -> None:
        for table, key, value, words in (
            ("advisories", "db-path", "~/.cargo/advisory-dbs", "db-path must be"),
            ("advisories", "db-urls", ["https://example.invalid/advisory-db"], "db-urls must be"),
            ("advisories", "unmaintained", "none", "unmaintained must be"),
            ("advisories", "unsound", "workspace", "unsound must be"),
            ("advisories", "disable-yank-checking", True, "disable-yank-checking is not allowed"),
            ("bans", "skip", ["rsa"], "skip is not allowed"),
            ("graph", "ignore", ["rsa"], "ignore is not allowed"),
            ("graph", "all-features", False, "all-features must be"),
            ("graph", "exclude", ["rsa"], "exclude is not allowed"),
            ("graph", "targets", ["wasm32-wasip1"], "targets is not allowed"),
        ):
            with self.subTest(key=key):
                cfg = config()
                self.assertEqual(problems(cfg), [])
                cfg[table][key] = value
                self.assertProblem(cfg, words)
        for table, key in (("advisories", "unsound"), ("graph", "all-features")):
            with self.subTest(missing=key):
                cfg = config()
                del cfg[table][key]
                self.assertProblem(cfg, f"{key} must be")

    def test_a_key_or_table_outside_the_fixed_ones_fails(self) -> None:
        for key, value in (("exclude", ["rsa"]), ("targets", ["wasm32-wasip1"]), ("licenses", {})):
            with self.subTest(key=key):
                self.assertProblem({**config(), key: value}, f"{key} is not allowed at the top level")

    def test_a_new_baseline_entry_fails(self) -> None:
        found = check.problems(config(*map(baseline, sorted(OLD)), baseline("RUSTSEC-2099-0001")), BEFORE, OLD)
        self.assertEqual(len(found), 1, found)
        self.assertIn("not in the baseline", found[0])

    def test_an_entry_that_left_the_baseline_leaves_the_frozen_set(self) -> None:
        # Otherwise it could come back with the baseline reason.
        gone, *rest = sorted(OLD)
        for others in ([], [entry(gone, OWN)]):  # resolved, renewed
            cfg = config(*others, *map(baseline, rest))
            found = check.problems(cfg, BEFORE, OLD)
            self.assertEqual(len(found), 1, found)
            self.assertIn(f"{gone} is no longer a baseline entry", found[0])
            self.assertEqual(check.problems(cfg, BEFORE, frozenset(rest)), [])

    def test_an_entry_without_a_reason_fails(self) -> None:
        self.assertProblem(config("RUSTSEC-2099-0001"), "has no reason")
        self.assertProblem(config({"id": "RUSTSEC-2099-0001"}), "review by")
        self.assertProblem(config(entry("RUSTSEC-2099-0001", "accepted")), "review by")
        self.assertProblem(config(entry("RUSTSEC-2099-0001", "review by 2027-01-31")), "gives only a date")
        self.assertProblem(config({"reason": OWN}), "names no advisory id")

    def test_a_reason_of_its_own_passes_until_its_date(self) -> None:
        cfg = config(entry("RUSTSEC-2099-0001", OWN))
        self.assertEqual(problems(cfg), [])
        self.assertProblem(cfg, "has passed", datetime.date(2027, 2, 1))
        self.assertEqual(problems(cfg, None), [])  # pre-commit: no dates

    def test_a_date_more_than_a_year_ahead_fails(self) -> None:
        for days, words in ((366, None), (367, "more than 366 days ahead")):
            day = BEFORE + datetime.timedelta(days=days)
            cfg = config(entry("RUSTSEC-2099-0001", f"own; review by {day}"))
            if words:
                self.assertProblem(cfg, words)
            else:
                self.assertEqual(problems(cfg), [])

    def test_a_renewed_baseline_entry_needs_a_reason_of_its_own(self) -> None:
        for renewed in ("pre-existing, triage tracked privately", "Pre-existing, still"):
            self.assertProblem(config(entry("RUSTSEC-2098-0001", f"{renewed}; review by 2027-06-30")), "baseline wording")

    def test_a_reason_copied_from_another_entry_fails(self) -> None:
        for other in (OWN, OWN.replace("2027-01-31", "2027-03-31"), OWN.upper().replace("REVIEW BY", "review by")):
            with self.subTest(other=other):
                cfg = config(entry("RUSTSEC-2099-0001", OWN), entry("RUSTSEC-2099-0002", other))
                self.assertProblem(cfg, "give it a reason of its own")

    def test_an_entry_listed_twice_fails(self) -> None:
        self.assertProblem(config(baseline("RUSTSEC-2098-0001"), baseline("RUSTSEC-2098-0001")), "listed twice")

    def test_only_entries_within_30_days_are_expiring(self) -> None:
        cfg = config(
            entry("RUSTSEC-2099-0001", "own; review by 2027-01-31"), entry("RUSTSEC-2099-0002", "other; review by 2027-03-31")
        )
        today = datetime.date(2027, 1, 1)
        self.assertEqual(check.expiring(cfg, today), {datetime.date(2027, 1, 31): ["RUSTSEC-2099-0001"]})
        self.assertEqual(check.expiring(cfg, datetime.date(2026, 12, 31)), {})

    def test_an_impossible_review_by_date_fails(self) -> None:
        self.assertProblem(config(entry("RUSTSEC-2099-0001", "own; review by 2027-02-30")), "not a date")


if __name__ == "__main__":
    unittest.main()
