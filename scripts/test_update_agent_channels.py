#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
Hermetic tests for the multi-channel WRITE half of update-agent-versions.py.

The base suite (test_update_agent_versions.py) covers the two original
GitHub-release tools (claude-code, codex) whose nix shapes are bespoke.
This file exercises the two channel shapes added for the wider agent set:

  * "sources-asset" (github binaries, e.g. goose): a `<slug>-sources`
    attrset of {version: {platform: {asset, sha256}}}.
  * "npm-integrity" (npm CLIs, e.g. gemini): a `<slug>-npm` attrset of
    {version: "<sri>"}.

Both run in --cache --dry-run mode against a scratch agent-versions.nix that
contains ONLY the two new agents' (empty) scaffolding. claude-code/codex have
no cache fixture here, so they resolve to "no releases" and are skipped — this
also proves the env file is left untouched for agents that live on the Nix
side only (their DIY_*_VERSIONS keys are absent).
"""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT = REPO_ROOT / "scripts" / "update-agent-versions.py"
NOW_ISO = "2026-07-11T00:00:00Z"

GOOSE_PLATS = ("darwin-arm64", "darwin-x64", "linux-arm64", "linux-x64")


class TestFailure(AssertionError):
    pass


def _mk_nix(path: Path) -> None:
    path.write_text(
        "\n".join(
            [
                "{",
                '  goose-default = "1.40.0";',
                "  goose = [",
                '    "1.40.0"',
                "  ];",
                "  goose-sources = {",
                '    "1.40.0" = {',
                *[
                    line
                    for plat in GOOSE_PLATS
                    for line in (
                        f'      "{plat}" = {{',
                        f'        asset = "goose-{plat}.tar.gz";',
                        f'        sha256 = "{"a"*64}";',
                        "      };",
                    )
                ],
                "    };",
                "  };",
                '  gemini-default = "0.49.0";',
                "  gemini = [",
                '    "0.49.0"',
                "  ];",
                "  gemini-npm = {",
                '    "0.49.0" = "sha512-SEED0049";',
                "  };",
                "}",
                "",
            ]
        ),
        encoding="utf-8",
    )


def _mk_cache(cache_dir: Path) -> None:
    # goose: github releases array (in-window 1.40.0 already present, 1.41.0 new).
    (cache_dir / "goose-releases.json").write_text(
        json.dumps(
            [
                {"tag_name": "v1.41.0", "draft": False, "prerelease": False,
                 "published_at": "2026-07-03T00:00:00Z"},
                {"tag_name": "v1.40.0", "draft": False, "prerelease": False,
                 "published_at": "2026-06-01T00:00:00Z"},
            ]
        ),
        encoding="utf-8",
    )
    # gemini: npm packument (0.49.0 present, 0.50.0 new; a prerelease filtered).
    (cache_dir / "gemini-releases.json").write_text(
        json.dumps(
            {
                "name": "@google/gemini-cli",
                "versions": {
                    "0.49.0": {"dist": {"integrity": "sha512-SEED0049"}},
                    "0.50.0": {"dist": {"integrity": "sha512-NEW0050"}},
                    "0.51.0-rc1": {"dist": {"integrity": "sha512-RC"}},
                },
                "time": {
                    "0.49.0": "2026-06-10T00:00:00Z",
                    "0.50.0": "2026-07-05T00:00:00Z",
                    "0.51.0-rc1": "2026-07-06T00:00:00Z",
                },
            }
        ),
        encoding="utf-8",
    )
    checksums = {
        "goose": {
            "1.41.0": {plat: (f"{plat[:2]}" + "b" * 62) for plat in GOOSE_PLATS},
        },
        # npm target_key is the literal string "npm".
        "gemini": {"0.50.0": {"npm": "sha512-NEW0050"}},
    }
    (cache_dir / "checksums.json").write_text(json.dumps(checksums), encoding="utf-8")


def _run(env_file: Path, nix_file: Path, cache_dir: Path) -> subprocess.CompletedProcess:
    return subprocess.run(
        [
            sys.executable, str(SCRIPT),
            "--env-file", str(env_file),
            "--nix-file", str(nix_file),
            "--cache", str(cache_dir),
            "--now", NOW_ISO,
            "--dry-run",
        ],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False,
    )


def test_new_channels_write_nix_only() -> None:
    with tempfile.TemporaryDirectory(prefix="ah-update-channels-") as tmp:
        tmp = Path(tmp)
        env_file = tmp / "toolchain-versions.env"
        env_file.write_text("# scratch, no agent keys\n", encoding="utf-8")
        nix_file = tmp / "agent-versions.nix"
        cache = tmp / "cache"
        cache.mkdir()
        _mk_nix(nix_file)
        _mk_cache(cache)

        result = _run(env_file, nix_file, cache)
        if result.returncode != 2:
            raise TestFailure(
                f"expected exit 2 (changes), got {result.returncode}\n"
                f"stdout={result.stdout}\nstderr={result.stderr}"
            )
        out = result.stdout
        # goose 1.41.0 added to list + a sources block with a real asset name.
        for needle in (
            '+    "1.41.0"',
            'asset = "goose-x86_64-unknown-linux-gnu.tar.gz";',
            '+    "0.50.0"',                 # gemini list
            '"0.50.0" = "sha512-NEW0050";',  # gemini integrity
        ):
            if needle not in out:
                raise TestFailure(f"missing {needle!r} in dry-run diff:\n{out}")
        # The env file must NOT be touched (no DIY_*_VERSIONS keys exist).
        if "toolchain-versions.env" in out and "+DIY_" in out:
            raise TestFailure(f"env file unexpectedly modified:\n{out}")
        # The prerelease must not leak.
        if "0.51.0-rc1" in out:
            raise TestFailure(f"prerelease leaked into diff:\n{out}")


COPILOT_PLATS = ("darwin-arm64", "darwin-x64", "linux-arm64", "linux-x64")


def _mk_nix_copilot(path: Path) -> None:
    path.write_text(
        "\n".join(
            [
                "{",
                '  copilot-default = "1.0.4";',
                "  copilot = [",
                '    "1.0.4"',
                "  ];",
                "  copilot-sources = {",
                '    "1.0.4" = {',
                *[
                    line
                    for plat in COPILOT_PLATS
                    for line in (
                        f'      "{plat}" = {{',
                        f'        package = "@github/copilot-{plat}";',
                        '        integrity = "sha512-SEED";',
                        "      };",
                    )
                ],
                "    };",
                "  };",
                "}",
                "",
            ]
        ),
        encoding="utf-8",
    )


def _mk_cache_copilot(cache_dir: Path) -> None:
    (cache_dir / "copilot-releases.json").write_text(
        json.dumps(
            {
                "name": "@github/copilot",
                "versions": {
                    "1.0.4": {"dist": {"integrity": "sha512-LOADER4"}},
                    "1.0.5": {"dist": {"integrity": "sha512-LOADER5"}},
                    "1.0.6-0": {"dist": {"integrity": "sha512-RC"}},
                },
                "time": {
                    "1.0.4": "2026-06-10T00:00:00Z",
                    "1.0.5": "2026-07-05T00:00:00Z",
                    "1.0.6-0": "2026-07-06T00:00:00Z",
                },
            }
        ),
        encoding="utf-8",
    )
    # npm-platform cache: per (version, platform) integrity, keyed by nix slug.
    (cache_dir / "checksums.json").write_text(
        json.dumps(
            {"copilot": {"1.0.5": {plat: f"sha512-NEW-{plat}" for plat in COPILOT_PLATS}}}
        ),
        encoding="utf-8",
    )


def test_npm_platform_copilot() -> None:
    with tempfile.TemporaryDirectory(prefix="ah-update-copilot-") as tmp:
        tmp = Path(tmp)
        env_file = tmp / "toolchain-versions.env"
        env_file.write_text("# scratch\n", encoding="utf-8")
        nix_file = tmp / "agent-versions.nix"
        cache = tmp / "cache"
        cache.mkdir()
        _mk_nix_copilot(nix_file)
        _mk_cache_copilot(cache)

        result = subprocess.run(
            [
                sys.executable, str(SCRIPT),
                "--env-file", str(env_file),
                "--nix-file", str(nix_file),
                "--cache", str(cache),
                "--now", NOW_ISO,
                "--agents", "copilot",
                "--dry-run",
            ],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False,
        )
        if result.returncode != 2:
            raise TestFailure(
                f"expected exit 2, got {result.returncode}\n{result.stdout}\n{result.stderr}"
            )
        out = result.stdout
        for needle in (
            '+    "1.0.5"',                                  # added to list
            'package = "@github/copilot-linux-x64";',        # per-platform pkg
            'integrity = "sha512-NEW-darwin-arm64";',        # per-platform sri
        ):
            if needle not in out:
                raise TestFailure(f"missing {needle!r} in diff:\n{out}")
        if "1.0.6-0" in out:
            raise TestFailure(f"prerelease leaked:\n{out}")


def main() -> int:
    test_new_channels_write_nix_only()
    test_npm_platform_copilot()
    print("ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
