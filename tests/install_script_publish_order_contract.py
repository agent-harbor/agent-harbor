#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The install script goes live only after the repositories serve the keys it checks.

specs/Packaging.md, "Publishing the install script" (_design choice,
agent-upgrades 2026-12-16; the operator may overrule_): the bundled install
script pins the release keys and fetches them from the APT and YUM
repositories, so it goes live only after every repository it points at serves
them, and a release that fails before that leaves the previous script live.
Release dry run 49597614614's successor, 49732715414 (pin/0.6.29), showed both
halves of the problem: the bundler needs python3, which the release runners do
not carry, and the job that bundled the script also deployed it at once,
hours before build-and-upload-repos publishes the archive keyring.

Checked here:

1. release.yml's bundling step runs with a PATH that has no python3: the
   step's own command, run against a PATH holding every tool of this host
   except python3, bundles the script (the job brings python3 itself with
   `nix shell --inputs-from .`). install-script-distro-test.yml's harness
   step, which bundles too, brings python3 through scripts/with-python3.sh.
2. Only one job deploys the install script to Cloudflare Pages, and it
   depends, directly or through other jobs, on build-and-upload-repos and
   release-fleet-names-gate; it runs only when they succeeded and never on a
   dry run. The job that bundles the script deploys and purges nothing.

The YAML is parsed with PyYAML's BaseLoader (so `on:` stays a string key) and
check 1 runs the real bundler with the real `nix`: nothing is mocked. It is
skipped where `nix` is not on PATH.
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

import yaml

ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = ROOT / ".github/workflows"
RELEASE = WORKFLOWS / "release.yml"
DISTRO = WORKFLOWS / "install-script-distro-test.yml"
WITH_PYTHON3 = ROOT / "scripts/with-python3.sh"
DEPLOY = re.compile(r"wrangler pages deploy\b[^\n]*--project-name=agent-harbor-install")
BRINGS_PYTHON = re.compile(r"\bnix shell --inputs-from \. (?:\S+ )*nixpkgs#python3\b")


class Skip(Exception):
    pass


def jobs(path: Path) -> dict:
    return yaml.load(path.read_text(), Loader=yaml.BaseLoader)["jobs"]


def needs(job: dict) -> list[str]:
    value = job.get("needs", [])
    return [value] if isinstance(value, str) else list(value)


def ancestors(all_jobs: dict, name: str) -> set[str]:
    seen: set[str] = set()
    todo = needs(all_jobs[name])
    while todo:
        current = todo.pop()
        if current not in seen:
            seen.add(current)
            todo.extend(needs(all_jobs[current]))
    return seen


def step(job: dict, name: str) -> dict:
    found = [s for s in job.get("steps", []) if s.get("name") == name]
    assert len(found) == 1, f"expected one step named {name!r}, found {len(found)}"
    return found[0]


def path_without_python() -> str:
    """A directory linking every executable on this PATH except python and its variants."""
    shadow = Path(tempfile.mkdtemp(prefix="no-python-path-"))
    for directory in os.environ.get("PATH", "").split(os.pathsep):
        if not directory or not os.path.isdir(directory):
            continue
        for entry in os.scandir(directory):
            name = entry.name
            if re.match(r"python\d*(\.\d+)*(-config)?$", name) or (shadow / name).exists():
                continue
            if os.access(entry.path, os.X_OK) and not entry.is_dir():
                (shadow / name).symlink_to(entry.path)
    return str(shadow)


def bundling_step_runs_with_a_path_that_has_no_python3() -> None:
    if shutil.which("nix") is None:
        raise Skip("nix is not on PATH")
    script = step(jobs(RELEASE)["generate-install-script"], "Generate install script")["run"]
    out = Path(tempfile.mkdtemp(prefix="install-bundle-"))
    try:
        # The step writes to `dist` in the checkout; point it at a scratch
        # directory instead, and take the branch a release takes until a
        # signed Windows release exists (WINDOWS_LIVE=false).
        script = re.sub(r"\bdist\b", str(out / "dist"), script)
        shadow = path_without_python()
        env = dict(os.environ, PATH=shadow, WINDOWS_LIVE="false")
        assert shutil.which("python3", path=shadow) is None, "the test PATH still has python3"
        done = subprocess.run(["bash", "-e", "-o", "pipefail", "-c", script], cwd=ROOT, env=env,
                              capture_output=True, text=True, timeout=1200)
        assert done.returncode == 0, (
            f"the bundling step fails on a runner without python3 (exit {done.returncode}):\n"
            f"{done.stderr[-2000:]}")
        assert (out / "dist" / "install.sh").stat().st_size > 0, "no install.sh was bundled"
    finally:
        shutil.rmtree(out, ignore_errors=True)
    windows = [line for line in script.splitlines() if "powershell" in line]
    assert windows and all(BRINGS_PYTHON.search(line) for line in windows), \
        "the Windows branch of the bundling step does not bring python3"


def distro_test_harness_brings_python3() -> None:
    harness = [s for job in jobs(DISTRO).values() for s in job.get("steps", [])
               if "distro-test.sh run" in s.get("run", "")]
    assert len(harness) == 1, f"expected one step running distro-test.sh run, found {len(harness)}"
    # The harness's labels also reach the generic pool, which has no nix, so it
    # runs through with-python3.sh: nix shell where nix exists, else PATH
    # (tests/runner_tool_fallbacks_contract.py checks each branch).
    assert "scripts/with-python3.sh" in harness[0]["run"], \
        "install-script-distro-test.yml runs the bundling harness without bringing python3"
    assert re.search(r'"\$nix_bin" shell --inputs-from \. (?:\S+ )*nixpkgs#python3\b', WITH_PYTHON3.read_text()), \
        "scripts/with-python3.sh does not bring python3"


def install_script_goes_live_only_after_the_repositories_and_the_gate() -> None:
    all_jobs = jobs(RELEASE)
    deployers = [name for name, job in all_jobs.items()
                 if any(DEPLOY.search(s.get("run", "")) for s in job.get("steps", []))]
    assert len(deployers) == 1, f"expected one job deploying the install script, found {deployers}"
    (deployer,) = deployers
    assert deployer != "generate-install-script", "the job that bundles the script also deploys it"
    before = ancestors(all_jobs, deployer)
    for required in ("build-and-upload-repos", "release-fleet-names-gate"):
        assert required in before, f"{deployer} does not wait for {required}"
    condition = all_jobs[deployer].get("if", "")
    for required in ("build-and-upload-repos", "release-fleet-names-gate"):
        if required in needs(all_jobs[deployer]):
            assert f"needs.{required}.result == 'success'" in condition, \
                f"{deployer} can run when {required} did not succeed"
    assert "!inputs.dry_run" in condition, f"{deployer} can run on a dry run"
    assert "startsWith(github.ref, 'refs/tags/v')" in condition, f"{deployer} can run without a release tag"
    bundler = all_jobs["generate-install-script"]
    for s in bundler.get("steps", []):
        text = s.get("run", "")
        assert "wrangler" not in text and "purge_cache" not in text, \
            f"generate-install-script still deploys or purges ({s.get('name')})"


def main() -> int:
    failed = 0
    for case in (bundling_step_runs_with_a_path_that_has_no_python3, distro_test_harness_brings_python3,
                 install_script_goes_live_only_after_the_repositories_and_the_gate):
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
    print(f"Install script publish order contract {'FAILED' if failed else 'passed'}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
