#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Calibrate check-ledger-citations.py in BOTH directions.

A hook that is quiet on the real tree is indistinguishable from a hook that is
quiet on everything. Each case below is one variable away from a passing one.
"""
import subprocess, sys, tempfile, pathlib

HOOK = "scripts/hooks/check-ledger-citations.py"
P3 = "Third-Party-Web-Integration.part3-M16-M20a.milestones.org"
P1 = "Third-Party-Web-Integration.part1-M0-M10.milestones.org"

CASES = [
    # (name, file body, expected rc, a fragment the stderr must contain)
    ("positive: a correct citation resolves",
     f'//! `platform/specs/{P3}` §M20 "a USER-scope"\n', 0, ""),
    ("negative: part does not exist",
     '//! `platform/specs/Third-Party-Web-Integration.part9-M99-M99.milestones.org` §M99 "x"\n',
     1, "does not exist"),
    ("negative: part exists, milestone is not in it",
     f'//! `platform/specs/{P3}` §M4 "anything"\n', 1, "carries no M4 heading"),
    ("negative: phrase is in a NEIGHBOURING milestone, not the cited one",
     f'//! `platform/specs/{P3}` §M20 "MCP egress model and structural isolation"\n',
     1, "not inside M20's own extent"),
    ("positive control for the needle's SHAPE: the spec .md is not a citation",
     '//! `platform/specs/Third-Party-Web-Integration.md` lines 2226-2261.\n', 0, ""),
    ("known-absent: a file with no citation at all",
     '//! nothing to see here\n', 0, ""),
    ("positive: a part citation with no refinements resolves",
     f'   [[file:../platform/specs/{P1}][TPWI M9]].\n', 0, ""),
]

failures = []
for name, body, want_rc, want_text in CASES:
    with tempfile.NamedTemporaryFile("w", suffix=".rs", dir=".", delete=False) as fh:
        fh.write(body)
        probe = fh.name
    try:
        r = subprocess.run([sys.executable, HOOK, probe],
                           capture_output=True, text=True)
        ok = r.returncode == want_rc and (want_text in r.stderr if want_text else True)
        print(f"{'PASS' if ok else 'FAIL'}  rc={r.returncode} (want {want_rc})  {name}")
        if not ok:
            failures.append(name)
            if r.stderr.strip():
                print("      stderr:", r.stderr.strip().split("\n")[0][:140])
    finally:
        pathlib.Path(probe).unlink(missing_ok=True)

print(f"\n{len(CASES) - len(failures)}/{len(CASES)} calibration cases passed")
sys.exit(1 if failures else 0)
