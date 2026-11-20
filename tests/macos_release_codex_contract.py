#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The macOS release bundles the prebuilt codex and has a stated time limit.

Release dry run 44565465437 lost its macOS job to GitHub's default 360-minute
limit while it built `codex-0.128.0` (nixpkgs' `pkgs.codex`) from source: that
derivation is not on cache.nixos.org, release jobs cannot push to Attic, and
the build took one to more than three hours
(issues/2026-11-20-the-release-macos-job-hits-the-six-hour-default-limit-while-it-builds-codex-from-source.org).
The operator decided (C1 (a), Zahary Karadjov, 2026-11-20) that the bundle
takes upstream's prebuilt codex at 0.154.0, today's `codex-default`, through
`mkCodexVersionEntry` (nix/package-sets/tools.nix), and that `build-macos`
sets an explicit `timeout-minutes`.

This contract checks:

1. Statically, that `build-macos` in .github/workflows/release.yml sets
   `timeout-minutes` of at least 480, and that `ai-coding-agents` in
   nix/packages.nix takes `codex-default-package`, not `pkgs.codex`. It then
   re-runs those checks on mutated copies (the timeout removed or lowered,
   the wiring switched back to `pkgs.codex`) and requires each mutation to be
   rejected, so the static check cannot pass vacuously.
2. By evaluation (`nix eval`, nothing is built), that the codex inside
   `packages.aarch64-darwin.ai-coding-agents` is the store path of
   `codex-versions.<codex-default>`, that this entry is the prebuilt override
   (`passthru.agentHarborVersionOverride`, which `mkCodexVersionEntry` sets
   only on the upstream-tarball branch, never on `pkgs.codex`), and that its
   source is upstream's GitHub release tarball for aarch64-apple-darwin, and
   that `codex-default` is still the decided 0.154.0 (`DECIDED_CODEX_VERSION`).
   `--static-only` skips this part, for hosts without Nix.

No mocks: it parses the files the pipeline runs and evaluates the real flake.
"""

from __future__ import annotations

import copy
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys

import yaml

ROOT = Path(__file__).resolve().parents[1]
JOB = "build-macos"
# One successful dry run (43882771512) took 3 h 35 min with codex built from
# source; 480 is that plus headroom. The prebuilt codex removes the longest
# phase, so a lower limit would also hold, but a limit below a known passing
# run would turn a slow host into a failed release.
MIN_TIMEOUT_MINUTES = 480
SYSTEM = "aarch64-darwin"
# The version the operator decided the bundle ships (C1 (a)). The wiring
# follows `codex-default` so the bundle and the dev shell run one codex, but
# `codex-default` also moves with the Windows pin
# (scripts/agent_versions_common.py), and a bump there would otherwise change
# the released macOS codex without anyone deciding it. Moving this constant is
# that decision: update it together with `codex-default`, deliberately.
DECIDED_CODEX_VERSION = "0.154.0"


def ai_coding_agents_paths(packages_nix: str) -> str | None:
    """Return the `paths = [ ... ];` text of the `ai-coding-agents` symlinkJoin."""
    match = re.search(
        r"^\s*ai-coding-agents = pkgs\.symlinkJoin \{.*?paths = \[(.*?)\];",
        packages_nix,
        re.MULTILINE | re.DOTALL,
    )
    return match.group(1) if match else None


def static_violations(workflow: dict, packages_nix: str) -> list[str]:
    found: list[str] = []
    job = (workflow.get("jobs") or {}).get(JOB) or {}
    timeout = job.get("timeout-minutes")
    if not isinstance(timeout, int) or timeout < MIN_TIMEOUT_MINUTES:
        found.append(
            f"{JOB}: timeout-minutes must be an integer of at least {MIN_TIMEOUT_MINUTES}, is {timeout!r}"
        )
    paths = ai_coding_agents_paths(packages_nix)
    if paths is None:
        found.append("nix/packages.nix: no `ai-coding-agents = pkgs.symlinkJoin { ... paths = [ ... ]; }`")
        return found
    # Strip comments so a comment that names `pkgs.codex` does not count.
    code = "\n".join(line.split("#", 1)[0] for line in paths.splitlines())
    if re.search(r"\bpkgs\.codex\b(?!-)", code):
        found.append("nix/packages.nix: ai-coding-agents still bundles `pkgs.codex` (built from source)")
    if "codex-default-package" not in code:
        found.append("nix/packages.nix: ai-coding-agents does not bundle `codex-default-package`")
    return found


def static_mutations(workflow: dict, packages_nix: str):
    gone = copy.deepcopy(workflow)
    gone["jobs"][JOB].pop("timeout-minutes", None)
    yield f"{JOB} without timeout-minutes", gone, packages_nix
    default = copy.deepcopy(workflow)
    default["jobs"][JOB]["timeout-minutes"] = 360
    yield f"{JOB} at GitHub's default 360 minutes", default, packages_nix
    reverted = re.sub(
        r"(ai-coding-agents = pkgs\.symlinkJoin \{.*?paths = \[\s*)\S*codex-default-package",
        r"\1pkgs.codex",
        packages_nix,
        count=1,
        flags=re.DOTALL,
    )
    yield "ai-coding-agents back on pkgs.codex", workflow, reverted


EVAL_EXPR = r"""
let
  flake = builtins.getFlake (toString ROOT);
  legacy = flake.legacyPackages.SYSTEM;
  bundle = flake.packages.SYSTEM.ai-coding-agents;
  default = legacy.agentVersions.codex-default;
  codex = legacy.codex-versions.${default};
in {
  inherit default;
  codexName = codex.name;
  codexVersion = codex.version;
  prebuilt = codex.passthru.agentHarborVersionOverride or false;
  srcUrls = codex.src.urls or [ ];
  bundled = builtins.elem codex.outPath bundle.paths;
  bundlePaths = map (p: builtins.unsafeDiscardStringContext (toString p)) bundle.paths;
}
"""


def eval_violations() -> list[str]:
    nix = shutil.which("nix")
    if nix is None:
        return ["nix is not on PATH (pass --static-only to skip the evaluation)"]
    expr = EVAL_EXPR.replace("ROOT", json.dumps(str(ROOT))).replace("SYSTEM", SYSTEM)
    proc = subprocess.run(
        [nix, "eval", "--json", "--impure", "--expr", expr],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        return [f"nix eval failed ({proc.returncode}):\n{proc.stderr.strip()[-2000:]}"]
    data = json.loads(proc.stdout)
    found: list[str] = []
    if not data["prebuilt"]:
        found.append(
            f"codex-versions.{data['default']} ({data['codexName']}) is not the prebuilt override: "
            "mkCodexVersionEntry returned pkgs.codex, which builds from source"
        )
    if data["default"] != DECIDED_CODEX_VERSION:
        found.append(
            f"codex-default is {data['default']!r}, but the bundled codex was decided at "
            f"{DECIDED_CODEX_VERSION!r} (C1 (a)); moving the released codex needs that decision "
            "revisited and DECIDED_CODEX_VERSION updated with it"
        )
    if data["codexVersion"] != data["default"]:
        found.append(f"codex entry version {data['codexVersion']!r} != codex-default {data['default']!r}")
    expected_url = (
        f"https://github.com/openai/codex/releases/download/rust-v{data['default']}/"
        "codex-aarch64-apple-darwin.tar.gz"
    )
    if expected_url not in data["srcUrls"]:
        found.append(f"codex src is {data['srcUrls']!r}, expected {expected_url}")
    if not data["bundled"]:
        found.append(
            f"packages.{SYSTEM}.ai-coding-agents does not contain codex-versions.{data['default']}; "
            f"its paths are {data['bundlePaths']!r}"
        )
    return found


def main(argv: list[str]) -> int:
    static_only = "--static-only" in argv[1:]
    workflow = yaml.safe_load((ROOT / ".github/workflows/release.yml").read_text())
    packages_nix = (ROOT / "nix/packages.nix").read_text()
    failures = static_violations(workflow, packages_nix)
    for name, wf, pn in static_mutations(workflow, packages_nix):
        if not static_violations(wf, pn):
            failures.append(f"mutation not rejected: {name}")
    if not static_only:
        failures.extend(eval_violations())
    for line in failures:
        print(f"FAIL: {line}", file=sys.stderr)
    if failures:
        return 1
    scope = "static checks" if static_only else "static checks and evaluation"
    print(f"ok: the macOS release bundles the prebuilt codex and sets timeout-minutes ({scope})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
