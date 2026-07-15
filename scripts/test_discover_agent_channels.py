#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
Regression tests for the multi-channel discovery added on top of
scripts/discover-agent-versions.py.

The base test (test_discover_agent_versions.py) covers the two
GitHub-release tools that predate this work (claude-code, codex).  This
file exercises the two NEW distribution channels the rolling matrix now
supports, using a dedicated fixture dir so the shared claude/codex
snapshots stay untouched:

  1. A GitHub-release agent with target-triple assets (goose): proves the
     generic github path discovers in-window tags, filters prereleases and
     out-of-window tags, and proposes a fresh DIY_GOOSE_VERSIONS key even
     though the scratch env file never declared one.

  2. An npm-registry agent (gemini): proves the npm packument is normalized
     (versions + time map), prereleases with a '-' segment are filtered, and
     the out-of-window cut is applied on npm publish timestamps.

Cache mode tolerates missing fixtures, so this dir intentionally omits the
claude/codex snapshots — those tools simply contribute no updates here.
"""

from __future__ import annotations

import subprocess
import sys
import tempfile
from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT = REPO_ROOT / "scripts" / "discover-agent-versions.py"
FIXTURE_DIR = REPO_ROOT / "tests" / "fixtures" / "agent-channels"
NOW_ISO = "2026-07-11T00:00:00Z"

EXPECTED_GOOSE = ["1.40.0", "1.41.0"]
EXPECTED_GEMINI = ["0.49.0", "0.50.0"]
FILTERED_OUT = [
    "1.35.0",                         # goose: older than 60 days
    "1.42.0-rc1",                     # goose: prerelease
    "0.40.0",                         # gemini: older than 60 days
    "0.52.0-nightly",                 # gemini: prerelease ('-' segment)
]


class TestFailure(AssertionError):
    """Raised when a standalone regression test fails."""


def _run_script(env_file: Path) -> subprocess.CompletedProcess:
    return subprocess.run(
        [
            sys.executable, str(SCRIPT),
            "--env-file", str(env_file),
            "--cache", str(FIXTURE_DIR),
            "--now", NOW_ISO,
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        check=False,
    )


def test_github_and_npm_channels_discovered() -> None:
    with tempfile.TemporaryDirectory(prefix="ah-discover-channels-") as tmp:
        # Deliberately seed NEITHER plural key: the discover script must
        # append them (ensure_env_key) and show them as additions.
        env_path = Path(tmp) / "toolchain-versions.env"
        env_path.write_text("# scratch env\n", encoding="utf-8")

        result = _run_script(env_path)
        if result.returncode != 0:
            raise TestFailure(
                f"discover-agent-versions.py exited {result.returncode}\n"
                f"stdout={result.stdout!r}\nstderr={result.stderr!r}"
            )

        stdout = result.stdout
        expected_goose = "+DIY_GOOSE_VERSIONS=" + ",".join(EXPECTED_GOOSE)
        expected_gemini = "+DIY_GEMINI_VERSIONS=" + ",".join(EXPECTED_GEMINI)
        if expected_goose not in stdout:
            raise TestFailure(
                f"expected goose line missing:\nwant {expected_goose!r}\ngot:\n{stdout}"
            )
        if expected_gemini not in stdout:
            raise TestFailure(
                f"expected gemini line missing:\nwant {expected_gemini!r}\ngot:\n{stdout}"
            )
        for stale in FILTERED_OUT:
            if stale in stdout:
                raise TestFailure(
                    f"filtered-out version {stale!r} leaked into diff:\n{stdout}"
                )


def test_npm_normalization_unit() -> None:
    # Direct unit check of the npm packument normalizer.
    import importlib

    common = importlib.import_module("agent_versions_common")
    import json

    doc = json.loads((FIXTURE_DIR / "gemini-releases.json").read_text())
    releases = common.normalize_npm_releases(doc)
    by_ver = {r["tag_name"]: r for r in releases}
    if by_ver["0.50.0"]["published_at"] != "2026-07-05T00:00:00.000Z":
        raise TestFailure(f"npm publish time not mapped: {by_ver['0.50.0']}")
    if not by_ver["0.52.0-nightly.20260710.ga4c91ce19"]["prerelease"]:
        raise TestFailure("npm prerelease (with '-') not flagged")
    if by_ver["0.50.0"]["prerelease"]:
        raise TestFailure("stable npm version wrongly flagged as prerelease")


def main() -> int:
    sys.path.insert(0, str(REPO_ROOT / "scripts"))
    test_github_and_npm_channels_discovered()
    test_npm_normalization_unit()
    print("ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
