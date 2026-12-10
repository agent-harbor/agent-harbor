#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The Reprobuild dev environment provides `oq` on every platform oq ships for.

The TypeScript milestone readers (`js-libs/milestones-file`) and the ah-lib
loops built on them run `oq` as a subprocess: the `oqPath` option, else
`AH_OQ_BIN`, else `oq` on `PATH`. On Linux and macOS the Nix dev shell puts
it on `PATH`. On Windows the dev environment is `repro.nim` alone, so `oq`
is on `PATH` there only when `repro.nim` names it in `uses:` and the
`reprobuild-packages` revision `repro.lock` pins realizes it for each
Windows CPU at a version inside the declared range.

This contract checks that statically, from the files that decide it:

* `repro.nim`: the `uses:` entry for `oq` and its version range;
* `repro.lock`: the `reprobuild-packages` revision the environment resolves
  its catalog packages from;
* the sibling `reprobuild-packages` checkout (REPROBUILD_PACKAGES_ROOT,
  else `../reprobuild-packages`): `packages/interfaces/oq/repro.nim` AT THAT
  REVISION, read with `git show`, so a newer working tree cannot make a stale
  pin pass. Each required (os, cpu) needs a `tarball` arm whose declared
  `version` satisfies the range: the engine offers an arm without a version
  to unranged uses only.

It does not realize anything. Under `repro exec` on Linux the realized
archive is `$REPRO_PREFIX_OQ/oq` (a bare `oq` there is the Nix dev shell's,
which comes first on PATH); on a Windows host, `repro exec -- oq --version`.
"""

from __future__ import annotations

import os
from pathlib import Path
import re
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[1]
PACKAGE = "oq"
INTERFACE_PATH = "packages/interfaces/oq/repro.nim"
CATALOG_DEP = "reprobuild-packages"

# Every (os, cpu) upstream publishes an oq archive for. The Windows rows are
# the point of this contract; the others keep `repro.nim` honest on hosts
# that do not use the Nix dev shell.
REQUIRED_TARGETS = [
    ("windows", "x86_64"),
    ("windows", "aarch64"),
    ("linux", "x86_64"),
    ("linux", "aarch64"),
    ("macos", "aarch64"),
]


def uses_entries(repro_nim: str) -> list[str]:
    """The string selectors in the `uses:` block of `package agentHarbor`."""
    match = re.search(r"^  uses:\n(.*?)^  devEnv:", repro_nim, re.S | re.M)
    if not match:
        raise AssertionError("repro.nim has no `uses:` block followed by `devEnv:`")
    return re.findall(r'^\s+"([^"]+)"\s*$', match.group(1), re.M)


def selector_range(entries: list[str], package: str) -> str | None:
    """The range text of `package`'s entry ('' when unranged), or None."""
    for entry in entries:
        name, _, rng = entry.partition(" ")
        if name == package:
            return rng.strip()
    return None


def parse_version(text: str) -> tuple[int, ...]:
    return tuple(int(part) for part in text.split("."))


def satisfies(version: str, rng: str) -> bool:
    """`rng` is space-separated `>=X`, `<X`, `>X`, `<=X` or `=X` clauses."""
    have = parse_version(version)
    for clause in rng.split():
        op, want_text = re.fullmatch(r"(>=|<=|>|<|=)?(\d+(?:\.\d+)*)", clause).groups()
        want = parse_version(want_text)
        width = max(len(have), len(want))
        have_p = have + (0,) * (width - len(have))
        want_p = want + (0,) * (width - len(want))
        ok = {
            ">=": have_p >= want_p,
            ">": have_p > want_p,
            "<=": have_p <= want_p,
            "<": have_p < want_p,
            "=": have_p == want_p,
            None: have_p == want_p,
        }[op]
        if not ok:
            return False
    return True


def locked_catalog_revision(repro_lock: str) -> str:
    match = re.search(
        r'\{ name = "' + re.escape(CATALOG_DEP) + r'",[^}]*?revision = "([0-9a-f]{40})"',
        repro_lock,
    )
    if not match:
        raise AssertionError(f"repro.lock pins no {CATALOG_DEP} revision")
    return match.group(1)


def tarball_arms(interface: str) -> list[dict[str, str]]:
    """Each `tarball` arm's string fields, with Nim `const` names resolved."""
    consts = dict(re.findall(r'^\s+(\w+)\s*=\s*"([^"]*)"\s*$', interface, re.M))
    arms = []
    for chunk in re.split(r"^\s+tarball\s", interface, flags=re.M)[1:]:
        arm = {}
        for key, value in re.findall(r'\b(os|cpu|version|executablePath)\s*=\s*("[^"]*"|\w+)', chunk):
            arm.setdefault(key, value.strip('"') if value.startswith('"') else consts.get(value, ""))
        arms.append(arm)
    return arms


def check(repro_nim: str, repro_lock: str, show_interface) -> list[str]:
    """Problems found; `show_interface(rev)` returns the interface text or None."""
    rng = selector_range(uses_entries(repro_nim), PACKAGE)
    if rng is None:
        return [f'repro.nim `uses:` does not name "{PACKAGE}", so the Windows '
                "dev environment has no oq on PATH"]
    revision = locked_catalog_revision(repro_lock)
    interface = show_interface(revision)
    if interface is None:
        return [f"{CATALOG_DEP} at the repro.lock pin {revision} has no "
                f"{INTERFACE_PATH}: move the pin to a revision that declares oq"]
    arms = tarball_arms(interface)
    problems = []
    for os_name, cpu in REQUIRED_TARGETS:
        matching = [a for a in arms if a.get("os") == os_name and a.get("cpu") == cpu]
        if not matching:
            problems.append(f"{CATALOG_DEP}@{revision[:12]} has no oq tarball arm for {os_name}-{cpu}")
            continue
        if not any(a.get("version") and (not rng or satisfies(a["version"], rng)) for a in matching):
            offered = ", ".join(a.get("version") or "unversioned" for a in matching)
            problems.append(f"oq for {os_name}-{cpu} offers {offered}, none satisfies "
                            f'"{PACKAGE} {rng}"')
        if os_name == "windows" and not all(a.get("executablePath", "").endswith(".exe") for a in matching):
            problems.append(f"oq for {os_name}-{cpu} does not name oq.exe as its executable")
    return problems


def git_show(source_root: Path):
    def show(revision: str) -> str | None:
        result = subprocess.run(
            ["git", "-C", str(source_root), "show", f"{revision}:{INTERFACE_PATH}"],
            capture_output=True, text=True,
        )
        if result.returncode == 0:
            return result.stdout
        probe = subprocess.run(
            ["git", "-C", str(source_root), "cat-file", "-e", f"{revision}^{{commit}}"],
            capture_output=True,
        )
        if probe.returncode != 0:
            raise SystemExit(f"error: {source_root} does not have {revision}; fetch it first")
        return None
    return show


def self_test() -> None:
    """The contract rejects each way the environment can lose oq."""
    nim = '  uses:\n    "jq >=1.7"\n    "oq >=0.1"\n\n  devEnv:\n'
    lock = f'{{ name = "{CATALOG_DEP}", coord_kind = "vcs", revision = "{"a" * 40}" }}'
    arm = ('    tarball url = "u",\n      executablePath = "{exe}",\n'
           '      cpu = "{cpu}",\n      os = "{os}",\n      version = V\n')
    good = 'const\n  V = "0.1.0"\npackage oq:\n  provisioning:\n' + "".join(
        arm.format(os=o, cpu=c, exe="oq.exe" if o == "windows" else "oq") for o, c in REQUIRED_TARGETS)
    assert check(nim, lock, lambda _rev: good) == []
    assert check(nim.replace('    "oq >=0.1"\n', ""), lock, lambda _rev: good)
    assert check(nim, lock, lambda _rev: None)
    assert check(nim, lock, lambda _rev: good.replace('"aarch64",\n      os = "windows"', '"x"'))
    assert check(nim, lock, lambda _rev: good.replace("version = V\n", "\n"))
    assert check(nim.replace(">=0.1", ">=0.2"), lock, lambda _rev: good)
    assert check(nim, lock, lambda _rev: good.replace("oq.exe", "oq"))


def main() -> int:
    self_test()
    source_root = Path(os.environ.get("REPROBUILD_PACKAGES_ROOT")
                       or ROOT.parent / CATALOG_DEP)
    if not (source_root / ".git").exists():
        print(f"error: no {CATALOG_DEP} checkout at {source_root} "
              "(set REPROBUILD_PACKAGES_ROOT)", file=sys.stderr)
        return 2
    problems = check(
        (ROOT / "repro.nim").read_text(encoding="utf-8"),
        (ROOT / "repro.lock").read_text(encoding="utf-8"),
        git_show(source_root),
    )
    for problem in problems:
        print(f"FAIL: {problem}", file=sys.stderr)
    if problems:
        return 1
    print("repro dev env oq contract: ok (" + ", ".join(f"{o}-{c}" for o, c in REQUIRED_TARGETS) + ")")
    return 0


if __name__ == "__main__":
    sys.exit(main())
