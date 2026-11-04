#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Refuse a push whose WebUI dependency inputs moved without a repin.

`nix/webui-csr.nix` hashes every input of the fixed-output Yarn cache (the
root and workspace-member manifests, `yarn.lock`, `.yarnrc.yml`, the locked
platform input's `package.json` and the architecture override) and asserts
that hash against a pinned one, so a stale cache can never be substituted.
That assertion fires only when something builds `.#ah`, which is downstream
and long after the push: on 2026-10-31 `@electron/fuses` (bd442f4bee) reached
`agents` without a lockfile entry or a repin, and the fleet's dotfiles pin
build was the first thing to notice. It had happened before (be07ff4a2 after
11ee00dc7, and 4179bbe584).

Evaluating the fingerprint costs seconds and builds nothing, so this compares
the two at push time. It evaluates the pushed commit (prek's
PRE_COMMIT_TO_REF), not the checkout, so pushing another branch or pushing
with a staged repin is judged by what actually leaves. Run by hand it
evaluates the working tree. The fix it names, `just repin-webui-deps`,
refreshes `yarn.lock`, both pins and the oracle's copies in one step.

The `platform` input is private. When the platform submodule holds the
revision a commit locks, it is read from there (same revision, same content)
so the check needs no GitHub credentials.

What this cannot see: a repin that moves the fingerprint but leaves the
fixed-output hash stale. Only building the cache tells, which the helper does.

Native Windows has no Nix; there this check is skipped, and the evaluated
assertion still guards every Nix build.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
ATTRIBUTE = "webuiDependencyPins"
REPIN = "just repin-webui-deps"
ASSERTION = "WebUI dependency inputs changed"
NULL_SHA = "0" * 40


def verdict(pins: object) -> str | None:
    """Return why the pins disagree, or None when the push may proceed."""

    if not isinstance(pins, dict):
        return f"{ATTRIBUTE} did not evaluate to an attribute set"
    actual = pins.get("fingerprint")
    expected = pins.get("expectedFingerprint")
    if not isinstance(actual, str) or not isinstance(expected, str) or not actual or not expected:
        return f"{ATTRIBUTE} lacks a fingerprint or expectedFingerprint string"
    if actual == expected:
        return None
    return (
        "WebUI dependency inputs changed without a repin.\n"
        f"  pinned fingerprint:    {expected}\n"
        f"  evaluated fingerprint: {actual}\n"
        "A manifest, yarn.lock, .yarnrc.yml or the locked platform input moved,\n"
        "so `nix build .#ah` and every package embedding the WebUI fail to\n"
        "evaluate. Repin the fingerprint and the fixed-output cache together:\n"
        f"    {REPIN}\n"
        "then commit the result (nix/webui-csr.nix, tests/webui_csr_deps_contract.py\n"
        "and yarn.lock if it changed)."
    )


def git(*args: str) -> str | None:
    result = subprocess.run(["git", *args], cwd=ROOT, capture_output=True, text=True)
    return result.stdout.strip() if result.returncode == 0 else None


def platform_override(rev: str | None) -> list[str]:
    """`--override-input` reading the locked platform revision locally, if present."""

    lock = git("show", f"{rev}:flake.lock") if rev else None
    if lock is None:
        try:
            lock = (ROOT / "flake.lock").read_text(encoding="utf-8")
        except OSError:
            return []
    try:
        platform_rev = json.loads(lock)["nodes"]["platform"]["locked"]["rev"]
    except (ValueError, KeyError, TypeError):
        return []
    platform_dir = ROOT / "platform"
    probe = subprocess.run(
        ["git", "-C", str(platform_dir), "cat-file", "-e", f"{platform_rev}^{{commit}}"],
        capture_output=True,
    )
    if probe.returncode != 0:
        return []
    return [
        "--override-input",
        "platform",
        f"git+file://{platform_dir}?rev={platform_rev}&shallow=1",
    ]


def evaluate(flake: str, attribute: str, override: list[str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["nix", "eval", "--json", f"{flake}#{attribute}", *override],
        cwd=ROOT,
        capture_output=True,
        text=True,
    )


def main() -> int:
    if sys.platform in ("win32", "cygwin", "msys"):
        print("check-webui-deps-pin: no Nix on Windows; skipped.")
        return 0
    if shutil.which("nix") is None:
        print(
            "check-webui-deps-pin: no `nix` on PATH. Push from the dev shell (`nix develop`, direnv).",
            file=sys.stderr,
        )
        return 1

    pushed = os.environ.get("PRE_COMMIT_TO_REF")
    if pushed == NULL_SHA:
        return 0  # a branch deletion pushes no tree
    if pushed:
        rev = git("rev-parse", "--verify", f"{pushed}^{{commit}}")
        if rev is None:
            print(f"check-webui-deps-pin: cannot resolve pushed ref {pushed}", file=sys.stderr)
            return 1
        flake = f"git+file://{ROOT}?rev={rev}"
        label = rev[:12]
    else:
        rev = None
        flake = "."
        label = "the working tree"
    override = platform_override(rev)

    result = evaluate(flake, ATTRIBUTE, override)
    if result.returncode != 0 and "does not provide attribute" in result.stderr:
        # A commit from before the pins were exposed: its own assertion is the
        # same comparison, so evaluate the cache derivation instead.
        fallback = evaluate(flake, "webui-csr-deps.drvPath", override)
        if fallback.returncode == 0:
            return 0
        if ASSERTION in fallback.stderr:
            line = next(line for line in fallback.stderr.splitlines() if ASSERTION in line)
            print(
                f"At {label}, which predates `{REPIN}`:\n  {line.strip()}\n"
                f"Rebase onto agents, then run `{REPIN}`.",
                file=sys.stderr,
            )
            return 1
        result = fallback
    if result.returncode != 0:
        print(
            f"check-webui-deps-pin: could not evaluate {ATTRIBUTE} at {label}:\n{result.stderr.strip()}",
            file=sys.stderr,
        )
        return 1
    try:
        pins = json.loads(result.stdout)
    except json.JSONDecodeError as error:
        print(f"check-webui-deps-pin: {ATTRIBUTE} is not JSON: {error}", file=sys.stderr)
        return 1
    message = verdict(pins)
    if message is not None:
        print(f"At {label}: {message}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
