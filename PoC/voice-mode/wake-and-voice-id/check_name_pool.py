# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""manager_name_pool_meets_the_bar: the admitted Manager-name suggestion pool
agrees with its measurements and with the spec (VMP-M9 in
milestones/2026-11-02-Voice-Mode-Prototypes.milestones.org).

    python3 PoC/voice-mode/wake-and-voice-id/check_name_pool.py

Reads name-selection.md beside this file, whose candidate tables hold every
name measured with rank-names.sh, and its "Admitted suggestion pool" table,
and checks, with the bar the operator approved on 2026-11-03 (MN-Q3 in
specs/Voice-Channel.md, "The suggestion pool"):

  1. Every admitted name was measured and meets the bar: at least 19/24
     detected, at least 15/16 heard as the name by Whisper, and no false
     alarm. A name measured more than once must meet it in every run.
  2. Every measured name that meets the bar is either admitted or listed
     under "Left out by rule 1" with its reason, so no passing name is
     dropped silently.
  3. "Harbor" is not admitted (it fails the bar, and the spec forbids
     suggesting it).
  4. The pool size that specs/Voice-Channel.md states ("The admitted pool
     holds N names") is the number of admitted names.
  5. No name is both admitted and left out by rule 1, and no name is
     admitted twice.

Standard library only, no models: it checks the recorded numbers, it does
not re-measure them (rank-names.sh does that). check() is the library
entry point; tests/test_check_name_pool.py exercises it. Exit status 0 when every
check holds, 1 otherwise, each failure printed on its own line.
"""

import argparse
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
SELECTION = os.path.join(HERE, "name-selection.md")
SPEC = os.path.join(REPO, "specs", "Voice-Channel.md")

MIN_DETECTED = 19 / 24
MIN_HEARD = 15 / 16


def tables(text):
    """Yield (heading, header cells, rows of cells) for each markdown table,
    with the nearest heading above it."""
    heading, lines = "", text.splitlines()
    i = 0
    while i < len(lines):
        line = lines[i]
        if line.startswith("#"):
            heading = line.lstrip("#").strip()
        if line.startswith("|") and i + 1 < len(lines) and re.match(r"^\|[\s:|-]+\|$", lines[i + 1]):
            header = [c.strip().lower() for c in line.strip("|").split("|")]
            rows, i = [], i + 2
            while i < len(lines) and lines[i].startswith("|"):
                rows.append([c.strip() for c in lines[i].strip("|").split("|")])
                i += 1
            yield heading, header, rows
            continue
        i += 1


def fraction(cell):
    m = re.match(r"^(\d+)\s*/\s*(\d+)$", cell)
    return int(m.group(1)) / int(m.group(2)) if m else None


def meets_bar(row):
    detected, heard = fraction(row["detected"]), fraction(row["whisper"])
    return (detected is not None and heard is not None and detected >= MIN_DETECTED
            and heard >= MIN_HEARD and row["false alarms"].lower() == "none")


def check(selection_text, spec_text):
    """Check the pool in name-selection.md (selection_text) against its
    candidate tables and the pool size stated in Voice-Channel.md
    (spec_text). Returns (failures, summary): a list of one-line failure
    messages, empty when every check holds, and a one-line summary."""
    measured, admitted, failures = {}, [], []
    for heading, header, rows in tables(selection_text):
        cells = [dict(zip(header, r)) for r in rows]
        if heading == "Admitted suggestion pool":
            admitted = [c["name"] for c in cells]
        elif {"name", "detected", "false alarms", "whisper"} <= set(header):
            for c in cells:
                measured.setdefault(c["name"].lower(), []).append(c)

    # The section runs to the next heading; a pool section with no heading
    # after it would be cut off, so the end of the text also ends it.
    section = re.search(r"^### Left out by rule 1\n(.*?)(?=^#|\Z)", selection_text, re.M | re.S)
    left_out = set()
    if section:
        for m in re.finditer(r"^- \*\*(\w+)\*\*:\s*\S", section.group(1), re.M):
            left_out.add(m.group(1).lower())

    if not admitted:
        failures.append("name-selection.md has no 'Admitted suggestion pool' table")
    for name in admitted:
        runs = measured.get(name.lower())
        if not runs:
            failures.append(f"{name}: admitted but not in any candidate table")
        elif not all(meets_bar(r) for r in runs):
            failures.append(f"{name}: admitted but below the bar in a run: {runs}")
    pool = {n.lower() for n in admitted}
    if len(pool) != len(admitted):
        failures.append("the admitted pool lists a name twice")
    for name in sorted(left_out & pool):
        failures.append(f"{name}: both admitted and left out by rule 1")
    for name, runs in sorted(measured.items()):
        if all(meets_bar(r) for r in runs) and name not in pool and name not in left_out:
            failures.append(f"{name}: meets the bar but is neither admitted nor left out by rule 1")
    if "harbor" in pool:
        failures.append("Harbor is admitted")

    m = re.search(r"The admitted pool holds (\d+) names", spec_text)
    if not m:
        failures.append("specs/Voice-Channel.md does not state the pool size")
    elif int(m.group(1)) != len(admitted):
        failures.append(f"specs/Voice-Channel.md says {m.group(1)} names, the pool has {len(admitted)}")

    summary = (f"{len(admitted)} admitted names, {len(measured)} measured, {len(left_out)} left out by rule 1: "
               + ("ok" if not failures else f"{len(failures)} failure(s)"))
    return failures, summary


def main(argv=None):
    """Command line: --selection and --spec point the check at copies (the
    falsifying mutations in the milestone are run that way)."""
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--selection", default=SELECTION, help="name-selection.md to check")
    parser.add_argument("--spec", default=SPEC, help="Voice-Channel.md that states the pool size")
    args = parser.parse_args(argv)
    try:
        with open(args.selection, encoding="utf-8") as f:
            selection_text = f.read()
        with open(args.spec, encoding="utf-8") as f:
            spec_text = f.read()
    except OSError as e:
        print("FAIL", e)
        return 1
    failures, summary = check(selection_text, spec_text)
    for f in failures:
        print("FAIL", f)
    print(summary)
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
