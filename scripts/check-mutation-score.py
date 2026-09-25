#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Gate a cargo-mutants run: mutation score threshold + reviewed survivors.

Usage: check-mutation-score.py <mutants.out dir> <threshold-percent> <accepted-survivors file>

Reads `outcomes.json` written by cargo-mutants. The score is

    detected / (detected + missed)

where "detected" is caught + timeout (a mutant that hangs the isolation suite
is detected), and unviable mutants (that do not compile) are excluded.

Every missed mutant must be listed in the accepted-survivors file, one mutant
name per line exactly as cargo-mutants prints it (``#`` starts a comment and
each entry needs one: why the mutant cannot break an isolation invariant). A
missed mutant that is not listed fails the gate even when the score is above
the threshold: AH4 requires zero surviving invariant-breaking mutants, and a
survivor is invariant-breaking until someone has argued otherwise.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path


def load_accepted(path: Path) -> set[str]:
    accepted: set[str] = set()
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.split("#", 1)[0].strip()
        if line:
            accepted.add(line)
    return accepted


def main(argv: list[str]) -> int:
    if len(argv) != 4:
        print(__doc__, file=sys.stderr)
        return 64
    out_dir, threshold, accepted_path = Path(argv[1]), float(argv[2]), Path(argv[3])
    outcomes = json.loads((out_dir / "outcomes.json").read_text(encoding="utf-8"))

    counts = {"caught": 0, "timeout": 0, "missed": 0, "unviable": 0}
    missed: list[str] = []
    for outcome in outcomes.get("outcomes", []):
        scenario = outcome.get("scenario")
        if not isinstance(scenario, dict) or "Mutant" not in scenario:
            continue  # the baseline
        summary = str(outcome.get("summary", "")).lower()
        mutant = scenario["Mutant"]
        name = mutant.get("name") or mutant.get("description") or json.dumps(mutant)
        if summary.startswith("caught"):
            counts["caught"] += 1
        elif summary.startswith("timeout"):
            counts["timeout"] += 1
        elif summary.startswith("missed"):
            counts["missed"] += 1
            missed.append(name)
        elif summary.startswith("unviable"):
            counts["unviable"] += 1

    detected = counts["caught"] + counts["timeout"]
    judged = detected + counts["missed"]
    score = 100.0 * detected / judged if judged else 0.0
    print(
        f"mutants: caught={counts['caught']} timeout={counts['timeout']} "
        f"missed={counts['missed']} unviable={counts['unviable']} "
        f"score={score:.1f}% threshold={threshold:.1f}%"
    )

    accepted = load_accepted(accepted_path)
    unreviewed = [m for m in missed if m not in accepted]
    for m in missed:
        print(f"  survivor ({'accepted' if m in accepted else 'UNREVIEWED'}): {m}")

    failed = False
    if judged == 0:
        print("error: no mutant was judged", file=sys.stderr)
        failed = True
    if score < threshold:
        print(f"error: mutation score {score:.1f}% is below {threshold:.1f}%", file=sys.stderr)
        failed = True
    if unreviewed:
        print(
            f"error: {len(unreviewed)} surviving mutant(s) are not in {accepted_path}; "
            "add a killing test or, if the mutant cannot break an isolation "
            "invariant, list it there with the reason",
            file=sys.stderr,
        )
        failed = True
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
