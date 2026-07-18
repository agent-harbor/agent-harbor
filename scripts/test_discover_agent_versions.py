#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
Regression tests for scripts/discover-agent-versions.py.

Runs the discovery script against the checked-in fixture snapshots in
tests/fixtures/github-releases/ with a pinned reference "now" so behaviour
is deterministic.  Two paths are exercised:

  1. "with new versions" -- env file only lists the current singular value;
     the script should propose adding the other in-window releases from the
     fixture (and MUST filter out out-of-window / draft / prerelease
     entries).

  2. "no new versions" -- env file already lists every in-window release;
     the script should print the no-op sentinel and produce no diff hunks.
"""

from __future__ import annotations

import os
import subprocess
import sys
import tempfile
from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT = REPO_ROOT / "scripts" / "discover-agent-versions.py"
FIXTURE_DIR = REPO_ROOT / "tests" / "fixtures" / "github-releases"
NOW_ISO = "2026-07-11T00:00:00Z"

EXPECTED_IN_WINDOW_CLAUDE = ["2.1.137", "2.1.143", "2.1.180", "2.1.201"]
EXPECTED_IN_WINDOW_CODEX = ["0.130.0", "0.131.0", "0.132.0"]
FILTERED_OUT_TAGS = [
    "2.1.100",       # older than 60 days
    "2.1.120",       # older than 60 days
    "0.125.0",       # older than 60 days
    "0.128.0",       # older than 60 days
    "2.2.0-draft",   # draft: true
    "2.2.0-rc1",     # prerelease: true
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


def _write_env_file(path: Path, claude_versions: str, codex_versions: str) -> None:
    path.write_text(
        f"DIY_CLAUDE_CODE_VERSIONS={claude_versions}\n"
        f"DIY_CODEX_VERSIONS={codex_versions}\n",
        encoding="utf-8",
    )


def test_last_two_months_cut_proposes_new_versions() -> None:
    with tempfile.TemporaryDirectory(prefix="ah-discover-agents-") as tmp:
        env_path = Path(tmp) / "toolchain-versions.env"
        _write_env_file(env_path, "2.1.143", "0.131.0")

        result = _run_script(env_path)
        if result.returncode != 0:
            raise TestFailure(
                f"discover-agent-versions.py exited {result.returncode}\n"
                f"stdout={result.stdout!r}\nstderr={result.stderr!r}"
            )

        stdout = result.stdout
        expected_claude = "+DIY_CLAUDE_CODE_VERSIONS=" + ",".join(EXPECTED_IN_WINDOW_CLAUDE)
        expected_codex = "+DIY_CODEX_VERSIONS=" + ",".join(EXPECTED_IN_WINDOW_CODEX)
        if expected_claude not in stdout:
            raise TestFailure(
                f"expected claude line missing from diff:\nwant {expected_claude!r}\ngot:\n{stdout}"
            )
        if expected_codex not in stdout:
            raise TestFailure(
                f"expected codex line missing from diff:\nwant {expected_codex!r}\ngot:\n{stdout}"
            )
        for stale in FILTERED_OUT_TAGS:
            if stale in stdout:
                raise TestFailure(
                    f"filtered-out version {stale!r} leaked into diff:\n{stdout}"
                )


def test_no_new_versions_prints_noop_sentinel() -> None:
    with tempfile.TemporaryDirectory(prefix="ah-discover-agents-") as tmp:
        env_path = Path(tmp) / "toolchain-versions.env"
        _write_env_file(
            env_path,
            ",".join(EXPECTED_IN_WINDOW_CLAUDE),
            ",".join(EXPECTED_IN_WINDOW_CODEX),
        )

        result = _run_script(env_path)
        if result.returncode != 0:
            raise TestFailure(
                f"discover-agent-versions.py exited {result.returncode}\n"
                f"stdout={result.stdout!r}\nstderr={result.stderr!r}"
            )

        stdout = result.stdout
        if "No new agent releases" not in stdout:
            raise TestFailure(
                f"expected no-op sentinel missing from stdout:\n{stdout}"
            )
        for marker in ("+DIY_CLAUDE_CODE_VERSIONS", "+DIY_CODEX_VERSIONS", "---", "+++", "@@"):
            if marker in stdout:
                raise TestFailure(
                    f"unexpected diff marker {marker!r} in no-op stdout:\n{stdout}"
                )


def test_cursor_latest_build_proposed_in_nix() -> None:
    """Cursor's latest install-page build is proposed as an agent-versions.nix diff.

    Cursor is unix-only and lives only in the Nix file, discovered from the public
    install page (cache: cursor-install.txt). The GitHub env stays no-op.
    """
    with tempfile.TemporaryDirectory(prefix="ah-discover-cursor-") as tmp:
        tmp_path = Path(tmp)
        env_path = tmp_path / "toolchain-versions.env"
        _write_env_file(
            env_path,
            ",".join(EXPECTED_IN_WINDOW_CLAUDE),
            ",".join(EXPECTED_IN_WINDOW_CODEX),
        )
        nix_path = tmp_path / "agent-versions.nix"
        nix_path.write_text(
            "{\n"
            '  cursor-default = "2026.06.19-20-24-33-653a7fb";\n'
            "  cursor = [\n"
            '    "2026.05.24-dda726e"\n'
            '    "2026.06.19-20-24-33-653a7fb"\n'
            "  ];\n"
            "}\n",
            encoding="utf-8",
        )
        cache_dir = tmp_path / "cache"
        cache_dir.mkdir()
        for name in ("claude-code-releases.json", "codex-releases.json"):
            src = FIXTURE_DIR / name
            if src.exists():
                (cache_dir / name).write_bytes(src.read_bytes())
        (cache_dir / "cursor-install.txt").write_text("2026.07.10-deadbee\n", encoding="utf-8")

        result = subprocess.run(
            [
                sys.executable, str(SCRIPT),
                "--env-file", str(env_path),
                "--nix-file", str(nix_path),
                "--cache", str(cache_dir),
                "--now", NOW_ISO,
            ],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False,
        )
        if result.returncode != 0:
            raise TestFailure(
                f"discover-agent-versions.py exited {result.returncode}\n"
                f"stdout={result.stdout!r}\nstderr={result.stderr!r}"
            )
        stdout = result.stdout
        for want in (
            '+    "2026.07.10-deadbee"',
            '+  cursor-default = "2026.07.10-deadbee";',
        ):
            if want not in stdout:
                raise TestFailure(
                    f"expected cursor diff line missing:\nwant {want!r}\ngot:\n{stdout}"
                )
        for marker in ("+DIY_CLAUDE_CODE_VERSIONS", "+DIY_CODEX_VERSIONS"):
            if marker in stdout:
                raise TestFailure(
                    f"unexpected GitHub diff {marker!r} in cursor-only test:\n{stdout}"
                )


def test_grok_current_minor_patch_proposed_in_nix() -> None:
    """Grok's newest current-minor patch is proposed as an agent-versions.nix diff.

    Grok (xAI) is a vendor-CDN, nix-only agent with no release feed and no
    per-version publish dates. Discovery reads the stable channel pointer
    (cache: grok-stable.txt) plus the available current-minor patch list
    (cache: grok-available.txt) and unions the newest patches into the existing
    grok list. The GitHub env stays no-op.
    """
    with tempfile.TemporaryDirectory(prefix="ah-discover-grok-") as tmp:
        tmp_path = Path(tmp)
        env_path = tmp_path / "toolchain-versions.env"
        _write_env_file(
            env_path,
            ",".join(EXPECTED_IN_WINDOW_CLAUDE),
            ",".join(EXPECTED_IN_WINDOW_CODEX),
        )
        nix_path = tmp_path / "agent-versions.nix"
        nix_path.write_text(
            "{\n"
            '  grok-default = "0.2.103";\n'
            "  grok = [\n"
            '    "0.2.102"\n'
            '    "0.2.103"\n'
            "  ];\n"
            "}\n",
            encoding="utf-8",
        )
        cache_dir = tmp_path / "cache"
        cache_dir.mkdir()
        for name in ("claude-code-releases.json", "codex-releases.json"):
            src = FIXTURE_DIR / name
            if src.exists():
                (cache_dir / name).write_bytes(src.read_bytes())
        (cache_dir / "grok-stable.txt").write_text("0.2.104\n", encoding="utf-8")
        (cache_dir / "grok-available.txt").write_text(
            "0.2.102\n0.2.103\n0.2.104\n", encoding="utf-8"
        )

        result = subprocess.run(
            [
                sys.executable, str(SCRIPT),
                "--env-file", str(env_path),
                "--nix-file", str(nix_path),
                "--cache", str(cache_dir),
                "--now", NOW_ISO,
            ],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False,
        )
        if result.returncode != 0:
            raise TestFailure(
                f"discover-agent-versions.py exited {result.returncode}\n"
                f"stdout={result.stdout!r}\nstderr={result.stderr!r}"
            )
        stdout = result.stdout
        for want in (
            '+    "0.2.104"',
            '+  grok-default = "0.2.104";',
        ):
            if want not in stdout:
                raise TestFailure(
                    f"expected grok diff line missing:\nwant {want!r}\ngot:\n{stdout}"
                )
        for marker in ("+DIY_CLAUDE_CODE_VERSIONS", "+DIY_CODEX_VERSIONS"):
            if marker in stdout:
                raise TestFailure(
                    f"unexpected GitHub diff {marker!r} in grok-only test:\n{stdout}"
                )


def test_amp_cadence_cap_proposed_in_nix() -> None:
    """Amp's cadence-capped set (latest-per-day + dist-tags.latest) is proposed.

    Amp (Sourcegraph) is a continuous-deployment npm agent tracked with a
    cadence cap (AMP_WINDOW_CADENCE = "latest-per-day"): within the 60-day
    window keep AT MOST ONE build per calendar day (the latest published that
    day) plus dist-tags.latest. The fixture packument has, within window:
      * 2026-07-09 with TWO release builds — only the LATER one is proposed;
      * 2026-07-10 with one release build (== dist-tags.latest);
    and OUT of the cadence:
      * a >60-day-old release build (out of window);
      * a same-day `-dev` build (not a release build).
    The amp version list lives ONLY in agent-versions.nix (amp is nix-only). The
    GitHub env stays no-op.
    """
    with tempfile.TemporaryDirectory(prefix="ah-discover-amp-") as tmp:
        tmp_path = Path(tmp)
        env_path = tmp_path / "toolchain-versions.env"
        _write_env_file(
            env_path,
            ",".join(EXPECTED_IN_WINDOW_CLAUDE),
            ",".join(EXPECTED_IN_WINDOW_CODEX),
        )
        nix_path = tmp_path / "agent-versions.nix"
        nix_path.write_text(
            "{\n"
            '  amp-default = "0.0.0-placeholder";\n'
            "  amp = [\n"
            "  ];\n"
            "}\n",
            encoding="utf-8",
        )
        cache_dir = tmp_path / "cache"
        cache_dir.mkdir()
        for name in ("claude-code-releases.json", "codex-releases.json"):
            src = FIXTURE_DIR / name
            if src.exists():
                (cache_dir / name).write_bytes(src.read_bytes())
        # The amp packument fixture is stored under a name the OTHER discovery
        # tests (which point --cache at FIXTURE_DIR directly) do NOT pick up, so
        # amp_diff stays a no-op for them; copy it in as the amp cache filename
        # (amp-releases.json) only for this test.
        (cache_dir / "amp-releases.json").write_bytes(
            (FIXTURE_DIR / "amp-packument.fixture.json").read_bytes()
        )

        result = subprocess.run(
            [
                sys.executable, str(SCRIPT),
                "--env-file", str(env_path),
                "--nix-file", str(nix_path),
                "--cache", str(cache_dir),
                "--now", NOW_ISO,
            ],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False,
        )
        if result.returncode != 0:
            raise TestFailure(
                f"discover-agent-versions.py exited {result.returncode}\n"
                f"stdout={result.stdout!r}\nstderr={result.stderr!r}"
            )
        stdout = result.stdout
        for want in (
            '+    "0.0.2000-gbbbbbb"',
            '+    "0.0.3000-gcccccc"',
            '+  amp-default = "0.0.3000-gcccccc";',
        ):
            if want not in stdout:
                raise TestFailure(
                    f"expected amp diff line missing:\nwant {want!r}\ngot:\n{stdout}"
                )
        # Cadence cap: the earlier same-day build, the out-of-window build, and
        # the -dev build must NOT be proposed.
        for dropped in ("0.0.1000-gaaaaaa", "0.0.500-gdddddd", "0.0.1500-dev"):
            if dropped in stdout:
                raise TestFailure(
                    f"cadence-dropped amp version {dropped!r} leaked into diff:\n{stdout}"
                )
        for marker in ("+DIY_CLAUDE_CODE_VERSIONS", "+DIY_CODEX_VERSIONS"):
            if marker in stdout:
                raise TestFailure(
                    f"unexpected GitHub diff {marker!r} in amp-only test:\n{stdout}"
                )


def main() -> int:
    test_last_two_months_cut_proposes_new_versions()
    test_no_new_versions_prints_noop_sentinel()
    test_cursor_latest_build_proposed_in_nix()
    test_grok_current_minor_patch_proposed_in_nix()
    test_amp_cadence_cap_proposed_in_nix()
    print("ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
