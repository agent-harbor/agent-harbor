#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Refuse a commit whose platform pin disagrees with itself.

The `platform` revision is written in five places, and `scripts/nix-override-
shim.sh` refuses to build unless they agree -- the override's whole point is
one immutable identity:

  1. the committed gitlink (`HEAD:platform`, or the staged one)
  2. `flake.lock`'s `nodes.platform.locked`
  3. `EXPECTED_PLATFORM_REV` / `EXPECTED_PLATFORM_LOCKED_IDENTITY` in
     `tests/devops_modules_ci_contract.py`
  4. and 5. `PLATFORM_REV` / `PLATFORM_NAR` / `PLATFORM_LAST_MODIFIED` in the
     two `PLATFORM_IDENTITY_ORACLES` that contract parses

`tests/devops_modules_ci_contract.py` already proves this in CI, which is the
problem: a bump of the gitlink alone passes every local hook and turns `lint`
red an hour later, in a job that names neither the bump nor its author. That
happened three times in one working session (5316eb413 -> 8c2e165 ->
6f57659 -> 1abbc5a1 -> 8ad881e97), each time found by reading a CI log.

So this says the same thing at `git commit`, where the fix is one edit away.
Refresh the four followers with the revision the gitlink names:

    nix flake prefetch github:agent-harbor/platform/<rev> --json

reports the `narHash` and `lastModified` to copy.
"""

from __future__ import annotations

import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
LOCK = ROOT / "flake.lock"
CONTRACT = ROOT / "tests" / "devops_modules_ci_contract.py"
ORACLES = (
    ROOT / "tests" / "ah_migrate_reproducibility_contract.py",
    ROOT / "tests" / "nix_flake_output_contract.py",
)


def gitlink() -> str | None:
    """The staged platform gitlink, falling back to the committed one."""
    for revision in (":platform", "HEAD:platform"):
        result = subprocess.run(
            ["git", "-C", str(ROOT), "rev-parse", revision],
            capture_output=True,
            text=True,
            check=False,
        )
        if result.returncode == 0:
            return result.stdout.strip()
    return None


def locked() -> dict[str, object] | None:
    try:
        node = json.loads(LOCK.read_text(encoding="utf-8"))["nodes"]["platform"]
    except (OSError, ValueError, KeyError):
        return None
    value = node.get("locked")
    return value if isinstance(value, dict) else None


def constant(path: Path, name: str) -> str | None:
    try:
        source = path.read_text(encoding="utf-8")
    except OSError:
        return None
    found = re.search(rf'^{name} = "([^"]+)"', source, re.MULTILINE)
    if found:
        return found.group(1)
    found = re.search(rf"^{name} = (\d+)", source, re.MULTILINE)
    return found.group(1) if found else None


def main() -> int:
    link = gitlink()
    if link is None:
        # No platform gitlink to agree with (a checkout without the
        # submodule registered): nothing this hook can judge.
        return 0
    lock = locked()
    if lock is None:
        print("platform pin: flake.lock has no readable platform.locked node", file=sys.stderr)
        return 1

    expected = {
        "rev": str(lock.get("rev")),
        "narHash": str(lock.get("narHash")),
        "lastModified": str(lock.get("lastModified")),
    }
    problems: list[str] = []
    if expected["rev"] != link:
        problems.append(
            f"the gitlink is {link} but flake.lock locks {expected['rev']}"
        )
    for name, want in (
        ("EXPECTED_PLATFORM_REV", expected["rev"]),
    ):
        got = constant(CONTRACT, name)
        if got != want:
            problems.append(f"{CONTRACT.name}: {name} is {got}, expected {want}")
    contract_source = CONTRACT.read_text(encoding="utf-8") if CONTRACT.exists() else ""
    for label, want in (("narHash", expected["narHash"]), ("lastModified", expected["lastModified"])):
        if want not in contract_source:
            problems.append(f"{CONTRACT.name}: the locked {label} {want} is not recorded")
    for oracle in ORACLES:
        for name, want in (
            ("PLATFORM_REV", expected["rev"]),
            ("PLATFORM_NAR", expected["narHash"]),
            ("PLATFORM_LAST_MODIFIED", expected["lastModified"]),
        ):
            got = constant(oracle, name)
            if got != want:
                problems.append(f"{oracle.name}: {name} is {got}, expected {want}")

    if not problems:
        return 0
    print("platform pin disagrees with itself:", file=sys.stderr)
    for problem in problems:
        print(f"  - {problem}", file=sys.stderr)
    print(
        "\nAll five must name one revision (see this hook's docstring).\n"
        f"  nix flake prefetch github:agent-harbor/platform/{link} --json",
        file=sys.stderr,
    )
    return 1


if __name__ == "__main__":
    sys.exit(main())
