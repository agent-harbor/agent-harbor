#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
Regression tests for scripts/check-agent-archive-coverage.py.

Two paths are exercised via ad-hoc fixture trees written into temporary
directories so the tests remain hermetic and don't depend on the state of
the checked-in agent-requests/ tree:

  1. "all present" — every version listed in the env file + Nix mirror
     has a matching agent-requests/<tool>/<version>/tools.json;
     the script MUST print "ok" and exit 0.

  2. "missing archive" — the env file lists a version that has no
     archive; the script MUST print a diagnostic that names the missing
     tool/version pair and the record-agent-archive hint, and exit 1.

The tests spawn the script as a subprocess to also exercise the CLI
entry point and argv plumbing.  Each scenario builds its own fixture
tree from scratch so ordering between tests is irrelevant.
"""

from __future__ import annotations

import subprocess
import sys
import tempfile
from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT = REPO_ROOT / "scripts" / "check-agent-archive-coverage.py"


class TestFailure(AssertionError):
    """Raised when a standalone regression test fails."""


def _write_env_file(path: Path, claude_versions: str, codex_versions: str) -> None:
    path.write_text(
        "# fixture toolchain-versions.env for coverage-gate tests\n"
        f"DIY_CLAUDE_CODE_VERSIONS={claude_versions}\n"
        f"DIY_CODEX_VERSIONS={codex_versions}\n",
        encoding="utf-8",
    )


def _write_nix_file(path: Path, claude_versions: list[str], codex_versions: list[str]) -> None:
    claude_body = " ".join(f'"{v}"' for v in claude_versions)
    codex_body = " ".join(f'"{v}"' for v in codex_versions)
    path.write_text(
        "# fixture agent-versions.nix for coverage-gate tests\n"
        "{\n"
        f"  claude-code = [ {claude_body} ];\n"
        f"  codex = [ {codex_body} ];\n"
        "}\n",
        encoding="utf-8",
    )


def _make_archive(root: Path, tool_slug: str, version: str) -> None:
    archive_dir = root / tool_slug / version
    archive_dir.mkdir(parents=True, exist_ok=True)
    (archive_dir / "tools.json").write_text("{}\n", encoding="utf-8")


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
    with tempfile.TemporaryDirectory(prefix="ah-cov-ok-") as tmp:
        tmp_path = Path(tmp)
        env_path = tmp_path / "toolchain-versions.env"
        nix_path = tmp_path / "agent-versions.nix"
        archives_dir = tmp_path / "agent-requests"

        # Env lists two claude-code versions; nix mirrors both and adds a
        # third — the union is what the script checks. Every version has
        # a matching archive so the run should succeed.
        _write_env_file(env_path, "2.1.137,2.1.143", "0.131.0")
        _write_nix_file(
            nix_path,
            claude_versions=["2.1.137", "2.1.143"],
            codex_versions=["0.130.0", "0.131.0"],
        )
        for version in ("2.1.137", "2.1.143"):
            _make_archive(archives_dir, "claude-code", version)
        for version in ("0.130.0", "0.131.0"):
            _make_archive(archives_dir, "codex", version)

        result = _run_script(env_path, nix_path, archives_dir)
        if result.returncode != 0:
            raise TestFailure(
                f"expected exit 0; got {result.returncode}\n"
                f"stdout={result.stdout!r}\nstderr={result.stderr!r}"
            )
        if result.stdout.strip() != "ok":
            raise TestFailure(
                f"expected stdout to be 'ok'; got {result.stdout!r}"
            )


def test_missing_archive_fails_with_actionable_hint() -> None:
    with tempfile.TemporaryDirectory(prefix="ah-cov-miss-") as tmp:
        tmp_path = Path(tmp)
        env_path = tmp_path / "toolchain-versions.env"
        nix_path = tmp_path / "agent-versions.nix"
        archives_dir = tmp_path / "agent-requests"

        # Env lists 2.1.137 (has archive) and 2.1.143 (does NOT). Nix
        # mirrors the same. Codex covers only 0.131.0 which has an
        # archive so the failure must be scoped to claude-code 2.1.143.
        _write_env_file(env_path, "2.1.137,2.1.143", "0.131.0")
        _write_nix_file(
            nix_path,
            claude_versions=["2.1.137", "2.1.143"],
            codex_versions=["0.131.0"],
        )
        _make_archive(archives_dir, "claude-code", "2.1.137")
        _make_archive(archives_dir, "codex", "0.131.0")

        result = _run_script(env_path, nix_path, archives_dir)
        if result.returncode == 0:
            raise TestFailure(
                f"expected non-zero exit; got 0\n"
                f"stdout={result.stdout!r}\nstderr={result.stderr!r}"
            )
        combined = result.stdout + result.stderr
        if "claude-code 2.1.143" not in combined:
            raise TestFailure(
                f"expected 'claude-code 2.1.143' in output; got:\n{combined}"
            )
        if "just record-agent-archive claude-code 2.1.143" not in combined:
            raise TestFailure(
                f"expected record-agent-archive hint; got:\n{combined}"
            )
        if "codex 0.131.0" in combined:
            raise TestFailure(
                f"codex 0.131.0 has an archive and must NOT appear in the "
                f"missing list; got:\n{combined}"
            )


def test_nix_only_version_fails_when_missing() -> None:
    """A version listed only in the Nix mirror (and NOT in the env file)
    must still trigger the coverage gate — Nix hosts iterate that list."""
    with tempfile.TemporaryDirectory(prefix="ah-cov-nix-") as tmp:
        tmp_path = Path(tmp)
        env_path = tmp_path / "toolchain-versions.env"
        nix_path = tmp_path / "agent-versions.nix"
        archives_dir = tmp_path / "agent-requests"

        _write_env_file(env_path, "2.1.137", "0.131.0")
        _write_nix_file(
            nix_path,
            claude_versions=["2.1.137"],
            codex_versions=["0.131.0", "0.132.0"],
        )
        _make_archive(archives_dir, "claude-code", "2.1.137")
        _make_archive(archives_dir, "codex", "0.131.0")
        # codex 0.132.0 archive intentionally omitted.

        result = _run_script(env_path, nix_path, archives_dir)
        if result.returncode == 0:
            raise TestFailure(
                f"expected non-zero exit; got 0\n"
                f"stdout={result.stdout!r}\nstderr={result.stderr!r}"
            )
        combined = result.stdout + result.stderr
        if "codex 0.132.0" not in combined:
            raise TestFailure(
                f"expected 'codex 0.132.0' in output; got:\n{combined}"
            )


def main() -> int:
    test_all_present_prints_ok()
    test_missing_archive_fails_with_actionable_hint()
    test_nix_only_version_fails_when_missing()
    print("ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
