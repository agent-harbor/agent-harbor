#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Release and distro-test steps work on every runner their labels can reach.

`[self-hosted, linux, x64]` matches both the NixOS bare-metal runners and the
generic ephemeral pool (metacraft-labs/infra
docs/runbooks/Ephemeral-Runner-Fleet.runbook.md, "Consequence for `runs-on`").
Release dry run 49976735281 (pin/0.6.29) failed on each kind:

- on gpu-server-001, which has no C++ compiler on the runner PATH, every
  `just` invocation stopped before its recipe ran: "c++: command not found ...
  Backtick failed with exit code 123", from the Justfile's top-level
  EVALS_LD_LIBRARY_PATH backtick. CI runs `just` recipes under
  `bash -euo pipefail` (scripts/nix-env.sh with CI set), so a missing tool in
  the pipeline fails the whole evaluation;
- on the garm-* pool, which has no nix, the distro harness failed with
  "nix: command not found" because it brought python3 with `nix shell`.

Checked here, with the real `just`, the real Justfile, the real `nix` and the
real scripts, against a PATH holding every tool of this host except the one
the runner lacks:

1. With no C++ compiler on PATH, `just --list` and the fleet-name scan
   (`just check-release-fleet-names <dir>`) both run, under CI=true as on the
   runners. No top-level Justfile assignment needs a compiler.
2. scripts/with-python3.sh, which the distro harness step runs through, takes
   python3 from `nix shell --inputs-from .` where nix exists, else from PATH,
   and otherwise stops with a GitHub `::error::` naming both missing tools.
   install-script-distro-test.yml runs the harness through it.

Nothing is mocked. Check 1 needs `just`, and the nix branch of check 2 needs
`nix`; each is skipped, with its reason printed, where its tool is missing.
"""

from __future__ import annotations

import os
import re
import shutil
import subprocess
import sys
import tempfile
import traceback
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
WITH_PYTHON3 = ROOT / "scripts/with-python3.sh"
DISTRO = ROOT / ".github/workflows/install-script-distro-test.yml"
COMPILERS = re.compile(r"(c\+\+|g\+\+|gcc|cc|clang(\+\+)?|[\w.-]+-(g\+\+|gcc|c\+\+|cc))(-[\d.]+)?$")
PYTHONS = re.compile(r"python\d*(\.\d+)*(-config)?$")
# Report the interpreter's own prefix: a nix shell python lives in /nix/store.
PROBE = ["python3", "-c", "import sys; print(sys.prefix)"]


class Skip(Exception):
    pass


def path_without(*excluded: re.Pattern[str]) -> str:
    """This PATH with every executable matching `excluded` removed.

    One shadow directory per PATH entry, in the same order, so a wrapper that
    looks further down PATH for the tool it wraps (the dev shell's
    dev-bin/just finds the real `just` that way) still finds it.
    """
    root = Path(tempfile.mkdtemp(prefix="runner-path-"))
    shadows = []
    for index, directory in enumerate(os.environ.get("PATH", "").split(os.pathsep)):
        if not directory or not os.path.isdir(directory):
            continue
        shadow = root / str(index)
        shadow.mkdir()
        for entry in os.scandir(directory):
            if any(p.match(entry.name) for p in excluded):
                continue
            if os.access(entry.path, os.X_OK) and not entry.is_dir():
                (shadow / entry.name).symlink_to(entry.path)
        shadows.append(str(shadow))
    return os.pathsep.join(shadows)


def run(cmd: list[str], path: str, **kw) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ, PATH=path, CI="true")
    return subprocess.run(cmd, cwd=ROOT, env=env, capture_output=True, text=True, timeout=600, **kw)


def shell_functions_env() -> str:
    """A BASH_ENV file defining `nix` and `python3` as shell functions.

    The dev shell exports BASH_ENV=scripts/nix-override-shim.sh, which defines a
    `nix` function in every non-interactive bash, so `command -v nix` is true
    with no nix binary on PATH, and `exec nix` then fails ("exec: nix: cannot
    execute: Is a directory", light-gate on gpu-server-001). with-python3.sh
    must look for the programs themselves.
    """
    fake = Path(tempfile.mkdtemp(prefix="bash-env-")) / "functions.sh"
    fake.write_text("nix() { echo 'the nix shell function ran' >&2; return 97; }\n"
                    "python3() { echo 'the python3 shell function ran' >&2; return 98; }\n")
    return str(fake)


def run_with_functions(cmd: list[str], path: str) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ, PATH=path, CI="true", BASH_ENV=shell_functions_env())
    return subprocess.run(cmd, cwd=ROOT, env=env, capture_output=True, text=True, timeout=600)


def just_runs_without_a_cxx_compiler() -> None:
    if shutil.which("just") is None:
        raise Skip("just is not on PATH")
    shadow = path_without(COMPILERS)
    for tool in ("c++", "g++", "gcc", "cc", "clang++"):
        assert shutil.which(tool, path=shadow) is None, f"the test PATH still has {tool}"
    listed = run(["just", "--list"], shadow)
    assert listed.returncode == 0, f"`just --list` fails without c++ (exit {listed.returncode}):\n{listed.stderr[-1500:]}"
    clean = Path(tempfile.mkdtemp(prefix="fleet-scan-"))
    try:
        (clean / "install.sh").write_text("#!/bin/sh\necho installed\n")
        scan = run(["just", "check-release-fleet-names", str(clean)], shadow)
        assert scan.returncode == 0, (
            f"`just check-release-fleet-names` fails without c++ (exit {scan.returncode}):\n"
            f"{scan.stdout[-800:]}{scan.stderr[-1500:]}")
    finally:
        shutil.rmtree(clean, ignore_errors=True)


def with_python3_prefers_nix() -> None:
    if shutil.which("nix") is None:
        raise Skip("nix is not on PATH")
    # No python3 on PATH, so only `nix shell` can supply the one that runs.
    shadow = path_without(PYTHONS)
    assert shutil.which("python3", path=shadow) is None, "the test PATH still has python3"
    done = run([str(WITH_PYTHON3), *PROBE], shadow)
    assert done.returncode == 0, f"with-python3.sh fails where nix exists:\n{done.stderr[-1500:]}"
    want = run(["nix", "shell", "--inputs-from", ".", "nixpkgs#python3", "-c", *PROBE], shadow)
    assert want.returncode == 0 and want.stdout.strip(), f"nix shell gives no python3:\n{want.stderr[-1500:]}"
    assert done.stdout.strip() == want.stdout.strip(), \
        f"with-python3.sh ran {done.stdout.strip()!r}, the flake's python3 is {want.stdout.strip()!r}"
    # With a different python3 on PATH as well, nix still wins: the pinned one.
    own = run(PROBE, os.environ["PATH"]).stdout.strip()
    if own and own != want.stdout.strip():
        both = run([str(WITH_PYTHON3), *PROBE], os.environ["PATH"])
        assert both.stdout.strip() == want.stdout.strip(), \
            f"with-python3.sh took PATH's python3 {both.stdout.strip()!r} although nix exists"
    else:
        print("  note: PATH's python3 is the flake's, so the nix-before-PATH order is not distinguished here")


def with_python3_falls_back_to_path() -> None:
    shadow = path_without(re.compile(r"nix$"))
    assert shutil.which("nix", path=shadow) is None, "the test PATH still has nix"
    expected = shutil.which("python3", path=shadow)
    if expected is None:
        raise Skip("this host has no python3 on PATH outside nix")
    done = run([str(WITH_PYTHON3), *PROBE], shadow)
    assert done.returncode == 0, f"with-python3.sh fails with python3 on PATH and no nix:\n{done.stderr[-1500:]}"
    want = run(PROBE, shadow).stdout.strip()
    assert done.stdout.strip() == want, f"with-python3.sh ran {done.stdout.strip()!r}, PATH has {want!r}"
    # A `nix` shell function (the dev shell's BASH_ENV) is not a nix program.
    done = run_with_functions([str(WITH_PYTHON3), *PROBE], shadow)
    assert done.returncode == 0 and done.stdout.strip() == want, (
        f"with-python3.sh, with `nix` a shell function and no nix program, ran "
        f"{done.stdout.strip()!r} (exit {done.returncode}), PATH has {want!r}:\n{done.stderr[-1500:]}")


def with_python3_names_what_is_missing() -> None:
    shadow = path_without(re.compile(r"nix$"), PYTHONS)
    for tool in ("nix", "python3"):
        assert shutil.which(tool, path=shadow) is None, f"the test PATH still has {tool}"
    done = run([str(WITH_PYTHON3), *PROBE], shadow)
    assert done.returncode != 0, "with-python3.sh succeeded with neither nix nor python3"
    error = [line for line in (done.stdout + done.stderr).splitlines() if line.startswith("::error")]
    assert error and "python3" in error[0] and "nix" in error[0], \
        f"with-python3.sh did not name the missing tools in a ::error:: line:\n{done.stdout}{done.stderr}"
    # Shell functions named nix and python3 are not the programs either.
    done = run_with_functions([str(WITH_PYTHON3), *PROBE], shadow)
    error = [line for line in (done.stdout + done.stderr).splitlines() if line.startswith("::error")]
    assert done.returncode != 0 and error and "python3" in error[0] and "nix" in error[0], (
        f"with-python3.sh, with nix and python3 only shell functions, did not stop with a ::error:: "
        f"(exit {done.returncode}):\n{done.stdout}{done.stderr}")


def distro_harness_runs_through_with_python3() -> None:
    text = DISTRO.read_text()
    lines = [line for line in text.splitlines() if "distro-test.sh run" in line]
    assert len(lines) == 1, f"expected one line running distro-test.sh run, found {len(lines)}"
    assert re.search(r"(^|\s)(\./)?scripts/with-python3\.sh\s+\S*distro-test\.sh run", lines[0]), \
        f"the distro harness does not run through scripts/with-python3.sh: {lines[0].strip()}"
    assert not re.search(r"(^|\s)nix\s", lines[0]), "the distro harness still calls nix directly"


def main() -> int:
    failed = 0
    for case in (just_runs_without_a_cxx_compiler, with_python3_prefers_nix, with_python3_falls_back_to_path,
                 with_python3_names_what_is_missing, distro_harness_runs_through_with_python3):
        try:
            case()
        except Skip as why:
            print(f"SKIP {case.__name__}: {why}")
        except Exception:
            failed += 1
            traceback.print_exc()
            print(f"FAIL {case.__name__}")
        else:
            print(f"PASS {case.__name__}")
    print(f"Runner tool fallbacks contract {'FAILED' if failed else 'passed'}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
