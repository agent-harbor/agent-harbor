#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check deny.toml's accepted advisories and the advisory database.

Always (the pre-commit hook, offline and date-free):

- deny.toml holds exactly the tables and settings of SETTINGS below, so no part of the graph and no class of advisory is left out, and only the
  pinned database is read;
- every entry of `[advisories] ignore` is a table with an `id` and a reason of
  its own that ends with "review by YYYY-MM-DD";
- the entries with the baseline reason are exactly those of BASELINE below:
  the baseline of advisories present when the gate was introduced only
  shrinks, and an entry that left it does not return;
- no reason reuses the baseline wording or, whatever its date, another entry's.

With --promotion (`just check-cargo-deny`), also:

- an entry whose review-by date has passed fails; from WARN_DAYS days before
  it, a warning names the entries and the days left; a date more than
  MAX_REVIEW_DAYS ahead fails;
- the advisory database snapshot (its commit and date come from the dev
  shell) is the one flake.lock pins, fails when older than DB_FAIL_DAYS and
  warns when older than DB_WARN_DAYS; its commit and date are printed.

Usage: check_cargo_deny_config.py [--config deny.toml] [--promotion]
           [--today YYYY-MM-DD] [--db-rev SHA] [--db-date YYYY-MM-DD]
           [--flake-lock flake.lock]
"""

from __future__ import annotations

import argparse
import datetime
import json
import os
import re
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BASELINE_REASON = "pre-existing, triage tracked privately; review by 2027-02-15"
BASELINE = frozenset(
    {
        "RUSTSEC-2017-0008",
        "RUSTSEC-2018-0017",
        "RUSTSEC-2021-0119",
        "RUSTSEC-2021-0145",
        "RUSTSEC-2022-0008",
        "RUSTSEC-2023-0018",
        "RUSTSEC-2023-0089",
        "RUSTSEC-2024-0363",
        "RUSTSEC-2024-0370",
        "RUSTSEC-2024-0375",
        "RUSTSEC-2024-0384",
        "RUSTSEC-2024-0388",
        "RUSTSEC-2024-0421",
        "RUSTSEC-2024-0429",
        "RUSTSEC-2024-0436",
        "RUSTSEC-2024-0449",
        "RUSTSEC-2025-0012",
        "RUSTSEC-2025-0017",
        "RUSTSEC-2025-0052",
        "RUSTSEC-2025-0134",
        "RUSTSEC-2025-0167",
        "RUSTSEC-2026-0002",
        "RUSTSEC-2026-0098",
        "RUSTSEC-2026-0099",
        "RUSTSEC-2026-0104",
        "RUSTSEC-2026-0173",
        "RUSTSEC-2026-0185",
        "RUSTSEC-2026-0186",
        "RUSTSEC-2026-0190",
        "RUSTSEC-2026-0192",
        "RUSTSEC-2026-0194",
        "RUSTSEC-2026-0195",
        "RUSTSEC-2026-0204",
        "RUSTSEC-2026-0206",
        "RUSTSEC-2026-0220",
        "RUSTSEC-2026-0221",
        "RUSTSEC-2026-0247",
        "RUSTSEC-2026-0253",
        "RUSTSEC-2026-0258",
        "RUSTSEC-2026-0285",
        "RUSTSEC-2026-0292",
        "RUSTSEC-2026-0338",
        "RUSTSEC-2026-0339",
        "RUSTSEC-2026-0340",
        "RUSTSEC-2026-0342",
        "RUSTSEC-2026-0346",
        "RUSTSEC-2026-0348",
        "RUSTSEC-2026-0349",
        "RUSTSEC-2026-0367",
        "RUSTSEC-2026-0368",
        "RUSTSEC-2026-0369",
        "RUSTSEC-2026-0370",
        "RUSTSEC-2026-0371",
        "RUSTSEC-2026-0372",
        "RUSTSEC-2026-0374",
        "RUSTSEC-2026-0381",
        "RUSTSEC-2026-0382",
        "RUSTSEC-2026-0383",
        "RUSTSEC-2026-0387",
        "RUSTSEC-2026-0391",
        "RUSTSEC-2026-0395",
        "RUSTSEC-2026-0396",
        "RUSTSEC-2026-0397",
        "RUSTSEC-2026-0398",
        "RUSTSEC-2026-0399",
        "RUSTSEC-2026-0400",
        "RUSTSEC-2026-0401",
        "RUSTSEC-2026-0402",
        "RUSTSEC-2026-0403",
        "RUSTSEC-2026-0404",
        "RUSTSEC-2026-0405",
        "RUSTSEC-2026-0406",
        "RUSTSEC-2026-0410",
        "RUSTSEC-2026-0429",
        "RUSTSEC-2026-0441",
        "RUSTSEC-2026-0459",
        "RUSTSEC-2026-0486",
        "RUSTSEC-2026-0523",
        "RUSTSEC-2026-0524",
        "RUSTSEC-2026-0538",
        "RUSTSEC-2026-0543",
        "RUSTSEC-2026-0545",
        "RUSTSEC-2026-0548",
        "RUSTSEC-2026-0555",
        "RUSTSEC-2026-0560",
        "RUSTSEC-2026-0561",
        "RUSTSEC-2026-0562",
        "RUSTSEC-2026-0563",
        "RUSTSEC-2026-0564",
        "RUSTSEC-2026-0565",
        "RUSTSEC-2026-0574",
        "RUSTSEC-2026-0575",
        "RUSTSEC-2026-0576",
        "RUSTSEC-2026-0577",
        "RUSTSEC-2026-0578",
        "RUSTSEC-2026-0579",
        "RUSTSEC-2026-0580",
        "RUSTSEC-2026-0581",
        "RUSTSEC-2026-0582",
        "RUSTSEC-2026-0592",
        "RUSTSEC-2026-0620",
        "RUSTSEC-2026-0649",
        "RUSTSEC-2026-0650",
        "RUSTSEC-2026-0659",
        "RUSTSEC-2026-0665",
        "RUSTSEC-2026-0666",
        "RUSTSEC-2026-0667",
        "RUSTSEC-2026-0668",
        "RUSTSEC-2026-0669",
    }
)
WARN_DAYS = 30
MAX_REVIEW_DAYS = 366
DB_WARN_DAYS = 14
DB_FAIL_DAYS = 45
# Everything deny.toml holds besides the ignored advisories. Other keys
# (`exclude`, `targets`, `disable-yank-checking`, ...) can narrow the check, so
# a new one is added here first, where a reviewer sees it.
SETTINGS = {
    "graph": {"all-features": True},
    "advisories": {
        "db-path": "$AH_CARGO_DENY_DB_PATH",
        "db-urls": ["https://github.com/RustSec/advisory-db"],
        # Both set: `unsound` defaults to direct dependencies only.
        "unmaintained": "all",
        "unsound": "all",
    },
    "bans": {"multiple-versions": "allow"},
}
REVIEW_BY = re.compile(r"review by (\d{4}-\d{2}-\d{2})$")


def problems(
    config: dict, today: datetime.date | None = None, baseline: frozenset[str] | None = None
) -> list[str]:
    """The problems of a parsed deny.toml; review-by dates only given today."""
    baseline = BASELINE if baseline is None else baseline
    found: list[str] = []
    for name in sorted(config.keys() - SETTINGS.keys()):
        found.append(f"{name} is not allowed at the top level: it could leave something out of the check")
    for table, settings in SETTINGS.items():
        allowed = settings.keys() | ({"ignore"} if table == "advisories" else set())
        actual = config.get(table, {})
        for key, value in settings.items():
            if actual.get(key) != value:
                found.append(f"[{table}] {key} must be {value!r}")
        for key in sorted(actual.keys() - allowed):
            found.append(f"[{table}] {key} is not allowed: it could leave something out of the check")
    ignore = config.get("advisories", {}).get("ignore", [])
    in_baseline: set[str] = set()
    ids: set[str] = set()
    own_reasons: dict[str, str] = {}
    for n, entry in enumerate(ignore, 1):
        if not isinstance(entry, dict):
            found.append(f"entry {n} ({entry!r}) has no reason: write {{ id = ..., reason = ... }}")
            continue
        ident = entry.get("id")
        reason = str(entry.get("reason", "")).strip()
        if not ident:
            found.append(f"entry {n} names no advisory id")
            continue
        if ident in ids:
            found.append(f"{ident} is listed twice")
        ids.add(ident)
        match = REVIEW_BY.search(reason)
        if not match:
            found.append(f"{ident}: the reason does not end with 'review by YYYY-MM-DD'")
            continue
        try:
            review_by = datetime.date.fromisoformat(match.group(1))
        except ValueError:
            found.append(f"{ident}: {match.group(1)} is not a date")
            continue
        if today is not None and today > review_by:
            found.append(f"{ident}: its review-by date {review_by} has passed; renew it with a fresh reason or remove it")
        if today is not None and (review_by - today).days > MAX_REVIEW_DAYS:
            found.append(f"{ident}: its review-by date {review_by} is more than {MAX_REVIEW_DAYS} days ahead")
        # What the reason says apart from its date.
        text = reason[: match.start()].strip(" ;,.-").casefold()
        if reason == BASELINE_REASON:
            in_baseline.add(ident)
            if ident not in baseline:
                found.append(
                    f"{ident} has the baseline reason but is not in the baseline, which only shrinks: "
                    "give it a reason of its own"
                )
        elif not text:
            found.append(f"{ident}: the reason gives only a date")
        elif text.startswith("pre-existing"):
            found.append(f"{ident}: a reason of its own must not reuse the baseline wording")
        elif text in own_reasons:
            found.append(f"{ident}: its reason is {own_reasons[text]}'s; give it a reason of its own")
        else:
            own_reasons[text] = ident
    for ident in sorted(baseline - in_baseline):
        found.append(f"{ident} is no longer a baseline entry: remove it from BASELINE in {Path(__file__).name}")
    return found


def expiring(config: dict, today: datetime.date) -> dict[datetime.date, list[str]]:
    """Review-by dates from today up to WARN_DAYS ahead, with their entries."""
    soon: dict[datetime.date, list[str]] = {}
    for entry in config.get("advisories", {}).get("ignore", []):
        if not isinstance(entry, dict):
            continue
        match = REVIEW_BY.search(str(entry.get("reason", "")).strip())
        try:
            review_by = datetime.date.fromisoformat(match.group(1)) if match else None
        except ValueError:
            review_by = None
        if review_by and 0 <= (review_by - today).days <= WARN_DAYS:
            soon.setdefault(review_by, []).append(str(entry.get("id")))
    return soon


def snapshot_age(db_date: datetime.date, today: datetime.date) -> tuple[list[str], list[str]]:
    """The problems and warnings of an advisory database snapshot's age."""
    age = (today - db_date).days
    if age < 0:
        return [f"the advisory database snapshot is dated {db_date}, after today ({today})"], []
    if age > DB_FAIL_DAYS:
        return [f"the advisory database snapshot of {db_date} is {age} days old (limit {DB_FAIL_DAYS}): run `just bump-advisory-db`"], []
    if age > DB_WARN_DAYS:
        return [], [f"WARNING: the advisory database snapshot of {db_date} is {age} days old; it fails after {DB_FAIL_DAYS}: run `just bump-advisory-db`"]
    return [], []


def locked_rev(flake_lock: Path) -> str:
    """The commit of the advisory database that flake.lock pins."""
    nodes = json.loads(flake_lock.read_text(encoding="utf-8"))["nodes"]
    return nodes["rustsec-advisory-db"]["locked"]["rev"]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--config", type=Path, default=ROOT / "deny.toml")
    parser.add_argument("--promotion", action="store_true", help="also check the dates and the database age")
    parser.add_argument("--today", type=datetime.date.fromisoformat, default=datetime.date.today())
    parser.add_argument("--db-rev", default=os.environ.get("AH_RUSTSEC_ADVISORY_DB_REV", ""))
    parser.add_argument("--db-date", default=os.environ.get("AH_RUSTSEC_ADVISORY_DB_DATE", ""))
    parser.add_argument("--flake-lock", type=Path, default=ROOT / "flake.lock")
    args = parser.parse_args(argv)
    name = args.config.name
    config = tomllib.loads(args.config.read_text(encoding="utf-8"))
    found = problems(config, args.today if args.promotion else None)
    warnings: list[str] = []
    if args.promotion:
        if not re.fullmatch(r"[0-9a-f]{40}", args.db_rev) or not args.db_date:
            found.append("no advisory database snapshot: run in the dev shell (AH_RUSTSEC_ADVISORY_DB_REV/_DATE)")
        else:
            db_date = datetime.date.fromisoformat(args.db_date)
            print(f"advisory-db: {args.db_rev} of {db_date} ({(args.today - db_date).days} days old)")
            if args.db_rev != locked_rev(args.flake_lock):
                found.append("the dev shell's advisory database is not the one flake.lock pins: reload the dev shell")
            old, warn = snapshot_age(db_date, args.today)
            found += old
            warnings += warn
        for review_by, idents in sorted(expiring(config, args.today).items()):
            warnings.append(
                f"WARNING: {len(idents)} ignored advisories reach their review-by date {review_by} in "
                f"{(review_by - args.today).days} days; renew each with a fresh reason or remove it: "
                + " ".join(sorted(idents))
            )
    for problem in found:
        print(f"{name}: {problem}", file=sys.stderr)
    if found:
        return 1
    for warning in warnings:
        print(f"{name}: {warning}", file=sys.stderr)
    ignore = config.get("advisories", {}).get("ignore", [])
    baseline = sum(1 for entry in ignore if entry.get("reason") == BASELINE_REASON)
    dates = "reasoned and current" if args.promotion else "reasoned (dates are checked at promotion)"
    print(f"{name}: {len(ignore)} ignored advisories, {baseline} of them baseline; all {dates}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
