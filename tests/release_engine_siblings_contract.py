#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Every sibling the reprobuild engine needs is checked out by our CI, at the engine's pin.

Workflows run metacraft-github-actions at `dev` (operator decision,
2026-12-01; tests/workflow_action_pins_contract.py), and its
`pins/reprobuild.json` picks the reprobuild engine that `setup-dev-env` runs.
`repro exec` compiles `repro.nim` against the sibling-first Nim packages the
engine's `config.nims` registers with `addSiblingFirstPackagePath`, each from a
checkout beside ours or its `*_SRC` variable. On the prebuilt-repro path nothing
in metacraft-github-actions provisions them (its
issues/2026-12-16-a-prebuilt-repro-leaves-the-engine-s-sibling-first-sources-unprovisioned.md),
so `.github/sibling-repos` must list each one, at the revision the engine pins.
Release dry run 49732715414 (pin/0.6.29, Windows x64) stopped in
`setup-dev-env` with "no acceptable source for SHM_GSET_SRC ... CLI_SPEC_SRC"
because the engine `dev` had moved to needed two siblings no list named.

This contract reads, over the network and at fixed commits once resolved:
the commit `dev` names in metacraft-github-actions, its `pins/reprobuild.json`,
and that engine's `config.nims`, `repro.lock`, `flake.lock` and
`.github/sibling-repos`. It resolves each sibling's pin as the engine's own
`pinnedSiblingRevision` does (its `repro.lock`, else a direct `flake.lock`
input, else its `.github/sibling-repos`), and requires `.github/sibling-repos`
here to list every one at that revision. Because `dev` moves, it goes red when
the engine starts needing a sibling we do not check out, which is the alarm
that was missing. Nothing is mocked. If GitHub cannot be reached it FAILS: it
never skips and passes.
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import tomllib
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
RELEASE = ROOT / ".github/workflows/release.yml"
OURS = ROOT / ".github/sibling-repos"
MGA = "metacraft-labs/metacraft-github-actions"
SHA = re.compile(r"^[0-9a-f]{40}$")
SIBLING_FIRST = re.compile(r'addSiblingFirstPackagePath\(\s*"\.\."\s*/\s*"([A-Za-z0-9_.-]+)"')


class Unreachable(Exception):
    """GitHub could not be read: the contract cannot be checked, so it fails."""


def fetch(repo: str, sha: str, path: str) -> str | None:
    """A file of a public repository at a commit; None when the file does not exist there."""
    url = f"https://raw.githubusercontent.com/{repo}/{sha}/{path}"
    try:
        with urllib.request.urlopen(urllib.request.Request(url, headers={"User-Agent": "release-contract"}),
                                    timeout=60) as response:
            return response.read().decode()
    except urllib.error.HTTPError as err:
        if err.code == 404:
            return None
        raise Unreachable(f"{url}: HTTP {err.code}") from err
    except (urllib.error.URLError, TimeoutError, OSError) as err:
        raise Unreachable(f"{url}: {err}") from err


def mga_ref() -> str:
    """The ref release.yml checks metacraft-github-actions out at by default."""
    found = set(re.findall(r"inputs\.mga-ref \|\| '([^']+)'", RELEASE.read_text()))
    assert len(found) == 1, f"release.yml names more than one default mga-ref: {sorted(found)}"
    return found.pop()


def resolve(repo: str, ref: str) -> str:
    if SHA.match(ref):
        return ref
    try:
        done = subprocess.run(["git", "ls-remote", f"https://github.com/{repo}.git", f"refs/heads/{ref}"],
                              capture_output=True, text=True, timeout=120,
                              env=dict(os.environ, GIT_TERMINAL_PROMPT="0"))
    except (OSError, subprocess.TimeoutExpired) as err:
        raise Unreachable(f"git ls-remote {repo} {ref}: {err}") from err
    sha = done.stdout.split()[0] if done.returncode == 0 and done.stdout.strip() else ""
    if not SHA.match(sha):
        raise Unreachable(f"git ls-remote {repo} {ref}: exit {done.returncode}: {done.stderr.strip()[-300:]}")
    return sha


def sibling_repos(text: str) -> dict[str, str]:
    """`[owner/]name[=|!=<rev>]` lines as name -> revision ("" when unpinned)."""
    pins: dict[str, str] = {}
    for line in text.splitlines():
        line = line.split("#", 1)[0].strip()
        if not line:
            continue
        match = re.match(r"^([^=!\s]+)\s*(?:!?=\s*(\S+))?$", line)
        assert match, f"unreadable sibling-repos line: {line!r}"
        name = match.group(1).rsplit("/", 1)[-1]
        pins[name] = match.group(2) or ""
    return pins


def lock_pins(text: str | None) -> dict[str, str]:
    if not text:
        return {}
    deps = tomllib.loads(text).get("deps", [])
    return {d["name"]: d.get("revision", "") for d in deps if d.get("coord_kind") == "vcs"}


def flake_pins(text: str | None) -> dict[str, str]:
    """Direct inputs of a flake.lock, keyed by the repository they fetch."""
    if not text:
        return {}
    lock = json.loads(text)
    nodes = lock.get("nodes", {})
    pins: dict[str, str] = {}
    for node_name in nodes.get(lock.get("root", "root"), {}).get("inputs", {}).values():
        if isinstance(node_name, list):
            continue  # a `follows`, not an input of its own
        locked = nodes.get(node_name, {}).get("locked", {})
        if locked.get("repo") and locked.get("rev"):
            pins.setdefault(locked["repo"], locked["rev"])
    return pins


def engine_requirements() -> tuple[str, str, dict[str, str]]:
    """(mga commit, engine commit, sibling -> pinned revision) for the engine `dev` installs."""
    ref = mga_ref()
    mga_sha = resolve(MGA, ref)
    pin_text = fetch(MGA, mga_sha, "pins/reprobuild.json")
    assert pin_text, f"{MGA}@{mga_sha} has no pins/reprobuild.json"
    pin = json.loads(pin_text)
    engine_repo = f"{pin['owner']}/{pin['repo']}"
    engine = pin["rev"]
    assert SHA.match(engine), f"pins/reprobuild.json names no commit: {engine!r}"
    config = fetch(engine_repo, engine, "config.nims")
    assert config, f"{engine_repo}@{engine} has no config.nims"
    siblings = SIBLING_FIRST.findall(config)
    assert siblings, f"{engine_repo}@{engine} config.nims registers no sibling-first package: the parse is stale"
    locked = lock_pins(fetch(engine_repo, engine, "repro.lock"))
    flaked = flake_pins(fetch(engine_repo, engine, "flake.lock"))
    listed = sibling_repos(fetch(engine_repo, engine, ".github/sibling-repos") or "")
    required: dict[str, str] = {}
    for name in siblings:
        rev = locked.get(name) or flaked.get(name) or listed.get(name, "")
        assert SHA.match(rev), f"engine {engine} pins no revision for {name} (lock, flake.lock or sibling-repos)"
        required[name] = rev
    return mga_sha, engine, required


def every_engine_sibling_is_checked_out_at_its_pin() -> None:
    mga_sha, engine, required = engine_requirements()
    ours = sibling_repos(OURS.read_text())
    wrong = []
    for name, rev in sorted(required.items()):
        if name not in ours:
            wrong.append(f"missing {name} (engine pins {rev})")
        elif ours[name] != rev:
            wrong.append(f"{name} at {ours[name] or 'no revision'}, engine pins {rev}")
    print(f"engine {engine} (from {MGA}@{mga_sha}) needs: "
          + ", ".join(f"{n}={r[:10]}" for n, r in sorted(required.items())))
    assert not wrong, ".github/sibling-repos does not provide the engine's siblings: " + "; ".join(wrong)


def main() -> int:
    try:
        every_engine_sibling_is_checked_out_at_its_pin()
    except Unreachable as err:
        print(f"FAIL: GitHub could not be read, so the contract cannot be checked: {err}")
        return 1
    except AssertionError as err:
        print(f"FAIL: {err}")
        return 1
    print("PASS every_engine_sibling_is_checked_out_at_its_pin")
    return 0


if __name__ == "__main__":
    sys.exit(main())
