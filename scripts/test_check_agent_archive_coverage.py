#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
Regression tests for scripts/check-agent-archive-coverage.py.

The gate enforces the CHANGE-POINT corpus invariants (see the script's
module docstring):

  a. RESOLVABILITY — every in-window version resolves to some archived
     version ``<=`` it; in particular the EARLIEST in-window version must
     carry its own baseline archive.
  b. NO REDUNDANCY — no two CONSECUTIVE committed in-window archives have
     byte-identical ``tools.json``.
  c. NO JUNK — every directory is a real in-window version of a known
     agent, or a documented ALLOWLIST entry.

The gate reads EVERY gated agent's window from ``nix/agent-versions.nix``
(claude-code, codex, opencode, goose, gemini, qwen, copilot, amp, grok,
minimax-code)
and errors if any gated agent has no window, so the fixture Nix file must
supply a window for all of them. Each scenario builds its own hermetic
fixture tree in a temp dir and drives the script as a subprocess, so
ordering between tests is irrelevant and the checked-in agent-requests/
tree is never touched.
"""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT = REPO_ROOT / "scripts" / "check-agent-archive-coverage.py"

# The nix attr name -> DIY env key mapping the gate itself uses (kept in
# sync with the TOOLS table in check-agent-archive-coverage.py). The tests
# only need the two keys they exercise for the env cross-check, but the
# whole mapping is spelled out so a new gated agent is obvious here too.
ENV_KEYS = {
    "claude-code": "DIY_CLAUDE_CODE_VERSIONS",
    "codex": "DIY_CODEX_VERSIONS",
    "opencode": "DIY_OPENCODE_VERSIONS",
    "goose": "DIY_GOOSE_VERSIONS",
    "gemini": "DIY_GEMINI_VERSIONS",
    "qwen": "DIY_QWEN_VERSIONS",
    "copilot": "DIY_COPILOT_VERSIONS",
    "amp": "DIY_AMP_VERSIONS",
    "grok": "DIY_GROK_VERSIONS",
    "minimax-code": "DIY_MINIMAX_CODE_VERSIONS",
}

# A realistic in-window version list for EVERY gated agent, in chronological
# (change-point authoritative) order. amp's opaque ``0.0.<epoch>-g<sha>``
# tags and grok's calendar-ish tags model the deliberately non-semver
# windows the gate must trust verbatim.
DEFAULT_WINDOWS: dict[str, list[str]] = {
    "claude-code": ["2.1.137", "2.1.143", "2.1.150"],
    "codex": ["0.130.0", "0.131.0", "0.132.0"],
    "opencode": ["1.14.35", "1.14.40"],
    "goose": ["1.12.0", "1.13.0"],
    "gemini": ["0.43.0", "0.44.0"],
    "qwen": ["0.16.0", "0.17.0"],
    "copilot": ["0.20.0", "0.21.0"],
    "amp": ["0.0.1783715322-g80d9f1", "0.0.1784232995-gb305b4"],
    "grok": ["0.1.0", "0.2.0"],
    "minimax-code": ["0.7.6", "0.7.7"],
}


class GateCheckFailure(AssertionError):
    """Raised when a standalone regression test fails."""


def _write_env_file(path: Path, env: dict[str, str] | None = None) -> None:
    """Write a fixture toolchain-versions.env. ``env`` maps a DIY_* key to a
    comma-separated version list; absent keys parse as empty (allowed)."""
    lines = ["# fixture toolchain-versions.env for coverage-gate tests"]
    for key, value in (env or {}).items():
        lines.append(f"{key}={value}")
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def _write_nix_file(path: Path, windows: dict[str, list[str]]) -> None:
    """Write a fixture agent-versions.nix carrying a window for EVERY gated
    agent (the gate errors on any agent with no window)."""
    body_lines = ["# fixture agent-versions.nix for coverage-gate tests", "{"]
    for attr, versions in windows.items():
        joined = " ".join(f'"{v}"' for v in versions)
        body_lines.append(f"  {attr} = [ {joined} ];")
    body_lines.append("}")
    path.write_text("\n".join(body_lines) + "\n", encoding="utf-8")


def _tools_json(marker: str) -> str:
    """A distinct canonical tools.json keyed by ``marker`` — two archives with
    the same marker are byte-identical (redundant), different markers differ."""
    return (
        json.dumps(
            [
                {
                    "function": {
                        "description": f"synthetic tool for {marker}",
                        "name": marker,
                        "parameters": {"properties": {}, "type": "object"},
                    },
                    "type": "function",
                }
            ],
            indent=2,
            sort_keys=True,
        )
        + "\n"
    )


def _make_archive(root: Path, tool_slug: str, version: str, marker: str | None = None) -> None:
    """Create agent-requests/<slug>/<version>/tools.json. By default the content
    is unique per (slug, version); pass an explicit ``marker`` to force two
    archives to share (redundant) or differ from those defaults."""
    archive_dir = root / tool_slug / version
    archive_dir.mkdir(parents=True, exist_ok=True)
    (archive_dir / "tools.json").write_text(
        _tools_json(marker or f"{tool_slug}-{version}"), encoding="utf-8"
    )


def _populate_baselines(archives_dir: Path, windows: dict[str, list[str]]) -> None:
    """Give every agent its earliest-in-window baseline anchor, so resolvability
    holds for all agents and a test can then introduce one targeted violation."""
    for slug, versions in windows.items():
        _make_archive(archives_dir, slug, versions[0])


def _fixture(tmp_path: Path) -> tuple[Path, Path, Path]:
    return (
        tmp_path / "toolchain-versions.env",
        tmp_path / "agent-versions.nix",
        tmp_path / "agent-requests",
    )


def _run_script(env_path: Path, nix_path: Path, archives_dir: Path) -> subprocess.CompletedProcess:
    return subprocess.run(
        [
            sys.executable,
            str(SCRIPT),
            "--env-file", str(env_path),
            "--nix-file", str(nix_path),
            "--archives-dir", str(archives_dir),
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        check=False,
    )


def test_all_present_prints_ok() -> None:
    """Every agent has its baseline anchor and a genuine (distinct) change
    point; env versions are all in-window — the gate must print ok / exit 0."""
    with tempfile.TemporaryDirectory(prefix="ah-cov-ok-") as tmp:
        env_path, nix_path, archives_dir = _fixture(Path(tmp))

        _write_nix_file(nix_path, DEFAULT_WINDOWS)
        _write_env_file(
            env_path,
            {
                "DIY_CLAUDE_CODE_VERSIONS": "2.1.137,2.1.143",
                "DIY_CODEX_VERSIONS": "0.130.0,0.131.0",
            },
        )
        _populate_baselines(archives_dir, DEFAULT_WINDOWS)
        # A real change point: codex 0.131.0 declares a schema distinct from the
        # 0.130.0 baseline, so the no-redundancy check sees a passing pair.
        _make_archive(archives_dir, "codex", "0.131.0", marker="codex-0.131.0-changed")

        result = _run_script(env_path, nix_path, archives_dir)
        if result.returncode != 0:
            raise GateCheckFailure(
                f"expected exit 0; got {result.returncode}\n"
                f"stdout={result.stdout!r}\nstderr={result.stderr!r}"
            )
        if result.stdout.strip() != "ok":
            raise GateCheckFailure(f"expected stdout to be 'ok'; got {result.stdout!r}")


def test_missing_baseline_fails_with_actionable_hint() -> None:
    """The earliest in-window version has no archive — resolvability must fail,
    name the exact tool/version, and emit the record-agent-archive hint."""
    with tempfile.TemporaryDirectory(prefix="ah-cov-miss-") as tmp:
        env_path, nix_path, archives_dir = _fixture(Path(tmp))

        _write_nix_file(nix_path, DEFAULT_WINDOWS)
        _write_env_file(
            env_path,
            {"DIY_CLAUDE_CODE_VERSIONS": "2.1.137,2.1.143"},
        )
        _populate_baselines(archives_dir, DEFAULT_WINDOWS)
        # Drop claude-code's baseline anchor (window[0] = 2.1.137).
        import shutil

        shutil.rmtree(archives_dir / "claude-code" / "2.1.137")

        result = _run_script(env_path, nix_path, archives_dir)
        if result.returncode == 0:
            raise GateCheckFailure(
                f"expected non-zero exit; got 0\n"
                f"stdout={result.stdout!r}\nstderr={result.stderr!r}"
            )
        combined = result.stdout + result.stderr
        if "claude-code 2.1.137" not in combined:
            raise GateCheckFailure(f"expected 'claude-code 2.1.137' in output; got:\n{combined}")
        if "just record-agent-archive claude-code 2.1.137" not in combined:
            raise GateCheckFailure(f"expected record-agent-archive hint; got:\n{combined}")
        # codex is fully anchored and must NOT be flagged.
        if "codex 0.130.0: no archived change-point" in combined:
            raise GateCheckFailure(
                f"codex 0.130.0 has a baseline and must NOT be flagged; got:\n{combined}"
            )


def test_resolvable_uncaptured_version_passes() -> None:
    """A later in-window version with NO archive of its own is fine under the
    change-point model: it resolves to the baseline change point at or before
    it. (Under the OLD one-archive-per-version gate this failed.)"""
    with tempfile.TemporaryDirectory(prefix="ah-cov-resolve-") as tmp:
        env_path, nix_path, archives_dir = _fixture(Path(tmp))

        _write_nix_file(nix_path, DEFAULT_WINDOWS)
        _write_env_file(env_path, {"DIY_CODEX_VERSIONS": "0.130.0"})
        _populate_baselines(archives_dir, DEFAULT_WINDOWS)
        # codex 0.131.0 and 0.132.0 have no archive; both resolve to the
        # 0.130.0 baseline. No violation.

        result = _run_script(env_path, nix_path, archives_dir)
        if result.returncode != 0:
            raise GateCheckFailure(
                f"expected exit 0 (uncaptured versions resolve); got {result.returncode}\n"
                f"stdout={result.stdout!r}\nstderr={result.stderr!r}"
            )
        if result.stdout.strip() != "ok":
            raise GateCheckFailure(f"expected stdout to be 'ok'; got {result.stdout!r}")


def test_redundant_duplicate_fails() -> None:
    """Two CONSECUTIVE committed change points with byte-identical tools.json
    are a redundant archive — the no-redundancy check must flag the pair."""
    with tempfile.TemporaryDirectory(prefix="ah-cov-dup-") as tmp:
        env_path, nix_path, archives_dir = _fixture(Path(tmp))

        _write_nix_file(nix_path, DEFAULT_WINDOWS)
        _write_env_file(env_path, {})
        _populate_baselines(archives_dir, DEFAULT_WINDOWS)
        # Commit a codex 0.131.0 archive byte-identical to the 0.130.0 baseline
        # (same marker) — a change point that did not change the schema.
        _make_archive(archives_dir, "codex", "0.130.0", marker="codex-dup")
        _make_archive(archives_dir, "codex", "0.131.0", marker="codex-dup")

        result = _run_script(env_path, nix_path, archives_dir)
        if result.returncode == 0:
            raise GateCheckFailure(
                f"expected non-zero exit; got 0\n"
                f"stdout={result.stdout!r}\nstderr={result.stderr!r}"
            )
        combined = result.stdout + result.stderr
        if "codex 0.131.0" not in combined or "redundant" not in combined:
            raise GateCheckFailure(f"expected redundant-archive diagnostic for codex 0.131.0; got:\n{combined}")


def test_junk_directory_fails() -> None:
    """A directory that is neither an in-window version nor an ALLOWLIST entry
    is junk and must be flagged with a remove/allowlist hint."""
    with tempfile.TemporaryDirectory(prefix="ah-cov-junk-") as tmp:
        env_path, nix_path, archives_dir = _fixture(Path(tmp))

        _write_nix_file(nix_path, DEFAULT_WINDOWS)
        _write_env_file(env_path, {})
        _populate_baselines(archives_dir, DEFAULT_WINDOWS)
        # 9.9.9 is not in codex's window and not on codex's allowlist.
        _make_archive(archives_dir, "codex", "9.9.9")

        result = _run_script(env_path, nix_path, archives_dir)
        if result.returncode == 0:
            raise GateCheckFailure(
                f"expected non-zero exit; got 0\n"
                f"stdout={result.stdout!r}\nstderr={result.stderr!r}"
            )
        combined = result.stdout + result.stderr
        if "codex 9.9.9" not in combined or "junk" not in combined:
            raise GateCheckFailure(f"expected junk-directory diagnostic for codex 9.9.9; got:\n{combined}")


def test_allowlisted_capability_fixture_passes() -> None:
    """Documented non-window capability fixtures (the ALLOWLIST + the
    gemini-cli stray-slug survey fixture) must NOT be flagged as junk."""
    with tempfile.TemporaryDirectory(prefix="ah-cov-allow-") as tmp:
        env_path, nix_path, archives_dir = _fixture(Path(tmp))

        _write_nix_file(nix_path, DEFAULT_WINDOWS)
        _write_env_file(env_path, {})
        _populate_baselines(archives_dir, DEFAULT_WINDOWS)
        # ALLOWLIST entries under real slugs (not in any window).
        _make_archive(archives_dir, "qwen", "0.14.5")
        _make_archive(archives_dir, "codex", "v0.11.1-acp")
        # ALLOWLIST_SLUGS: the deliberately mis-named gemini-cli survey fixture.
        _make_archive(archives_dir, "gemini-cli", "0.40.1")

        result = _run_script(env_path, nix_path, archives_dir)
        if result.returncode != 0:
            raise GateCheckFailure(
                f"expected exit 0 (allowlisted fixtures accepted); got {result.returncode}\n"
                f"stdout={result.stdout!r}\nstderr={result.stderr!r}"
            )
        if result.stdout.strip() != "ok":
            raise GateCheckFailure(f"expected stdout to be 'ok'; got {result.stdout!r}")


def test_env_version_outside_window_fails() -> None:
    """A version listed in the Windows DIY env file but absent from the Nix
    window cannot resolve and must be flagged (env/Nix drift)."""
    with tempfile.TemporaryDirectory(prefix="ah-cov-env-") as tmp:
        env_path, nix_path, archives_dir = _fixture(Path(tmp))

        _write_nix_file(nix_path, DEFAULT_WINDOWS)
        # 2.1.999 is not in claude-code's Nix window.
        _write_env_file(env_path, {"DIY_CLAUDE_CODE_VERSIONS": "2.1.137,2.1.999"})
        _populate_baselines(archives_dir, DEFAULT_WINDOWS)

        result = _run_script(env_path, nix_path, archives_dir)
        if result.returncode == 0:
            raise GateCheckFailure(
                f"expected non-zero exit; got 0\n"
                f"stdout={result.stdout!r}\nstderr={result.stderr!r}"
            )
        combined = result.stdout + result.stderr
        if "claude-code 2.1.999" not in combined:
            raise GateCheckFailure(f"expected 'claude-code 2.1.999' in output; got:\n{combined}")


def test_missing_window_reports_error() -> None:
    """If a gated agent has no window in the Nix file the gate must error
    (this is exactly the misconfiguration the gate is designed to catch)."""
    with tempfile.TemporaryDirectory(prefix="ah-cov-nowin-") as tmp:
        env_path, nix_path, archives_dir = _fixture(Path(tmp))

        windows = {k: v for k, v in DEFAULT_WINDOWS.items() if k != "grok"}
        _write_nix_file(nix_path, windows)
        _write_env_file(env_path, {})
        _populate_baselines(archives_dir, windows)

        result = _run_script(env_path, nix_path, archives_dir)
        if result.returncode == 0:
            raise GateCheckFailure(
                f"expected non-zero exit; got 0\n"
                f"stdout={result.stdout!r}\nstderr={result.stderr!r}"
            )
        combined = result.stdout + result.stderr
        if "grok" not in combined or "no version window found" not in combined:
            raise GateCheckFailure(f"expected 'grok ... no version window found'; got:\n{combined}")


def main() -> int:
    test_all_present_prints_ok()
    test_missing_baseline_fails_with_actionable_hint()
    test_resolvable_uncaptured_version_passes()
    test_redundant_duplicate_fails()
    test_junk_directory_fails()
    test_allowlisted_capability_fixture_passes()
    test_env_version_outside_window_fails()
    test_missing_window_reports_error()
    print("ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
