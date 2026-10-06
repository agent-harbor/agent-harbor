#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
Hermetic tests for ``scripts/update-agent-versions.py`` (M8 write half).

Every test constructs a self-contained fixture tree under a temp dir
(a scratch ``toolchain-versions.env`` + ``nix/agent-versions.nix`` + a
GitHub Releases JSON snapshot + a ``checksums.json``) and drives the
update script in ``--dry-run`` mode against it.  Fixtures are minimal —
they contain only the tools and versions each case exercises — so the
tests remain readable and stay decoupled from the checked-in prod state.

Cases (matching the M8 verification list):

  1. claude-artifact-checksums: live checksum acquisition keeps the Windows
     archive hashes separate from the raw macOS/Linux binary hashes.
  2. add-a-new-version: fixture has an in-window release the env file
     doesn't know about; the script's dry-run output must add the
     version to ``DIY_*_VERSIONS``, insert the per-target
     ``*_SHA256_*`` keys, and extend ``nix/agent-versions.nix``.
  3. drop-out-of-window: fixture has a currently-listed version whose
     upstream publish date is older than the window; the dry-run must
     remove it from the plural list, its SHA keys, and the nix mirror.
  4. singular-pin-outside-window: same as (3) but the stale version IS
     the ``DIY_*_VERSION`` singular pin — the script must print a
     WARNING, leave the file untouched, and exit 3.
  5. idempotence: a tree already reflecting the fixture's in-window
     versions produces no diff and exits 0.
  6. codex-code-mode-host: the optional per-release
     ``code-mode-host-sha256`` attribute is recorded (and backfilled) only
     for codex releases that publish the asset, and round-trips on re-run.
  7. stale-pin-warning: the "page a human" message renders for every tool
     shape in ``TOOLS``, including npm channels that have no env SHA keys.
  8. github-retries: transient GitHub API failures (5xx / rate limits) AND
     bodies that die mid-read are retried, and ``GITHUB_TOKEN`` is forwarded;
     a 404 still propagates.
  9. platform-sha-attrset: the renderer shared by claude-code/cursor/grok
     emits each tool's own attribute name and platform vocabulary.
"""

from __future__ import annotations

import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT = REPO_ROOT / "scripts" / "update-agent-versions.py"
NOW_ISO = "2026-07-11T00:00:00Z"
LOG_DIR = REPO_ROOT / "target" / "test-logs"


class TestFailure(AssertionError):
    """Raised when a standalone regression test fails."""


# ─────────────────────────────────────────────────────────────────────────
# Fixture helpers
# ─────────────────────────────────────────────────────────────────────────

# Two dummy hashes per role — deterministic, distinguishable in diffs.
_HEX_TEMPLATES = {
    "WIN32_X64":                 "aa11" + "0" * 60,
    "WIN32_ARM64":               "bb22" + "0" * 60,
    "X86_64_PC_WINDOWS_MSVC":    "cc33" + "0" * 60,
    "AARCH64_PC_WINDOWS_MSVC":   "dd44" + "0" * 60,
    "darwin-arm64":              "ee55" + "0" * 60,
    "darwin-x64":                "ff66" + "0" * 60,
    "linux-arm64":               "1177" + "0" * 60,
    "linux-x64":                 "2288" + "0" * 60,
}


# Codex publishes its Code Mode host as a separate, optional per-target
# release asset; in --cache mode its digest is keyed by "<platform>-code-mode-host".
_CODE_MODE_HOST_SUFFIX = "-code-mode-host"
_CODE_MODE_HOST_HEX = "9900" + "0" * 60


def _mk_checksums(
    claude_versions: list[str],
    codex_versions: list[str],
    codex_code_mode_host_versions: list[str] | None = None,
) -> dict:
    """Build a checksums.json fixture matching update-agent-versions.py's
    expected shape.

    ``codex_code_mode_host_versions`` selects which codex versions also
    publish a ``codex-code-mode-host-<triple>.tar.gz`` asset; the rest
    deliberately have no entry so the script must omit the attribute.
    """
    result: dict = {"claude-code": {}, "codex": {}}
    for v in claude_versions:
        result["claude-code"][v] = {
            "WIN32_X64":    _HEX_TEMPLATES["WIN32_X64"],
            "WIN32_ARM64":  _HEX_TEMPLATES["WIN32_ARM64"],
            "darwin-arm64": _HEX_TEMPLATES["darwin-arm64"],
            "darwin-x64":   _HEX_TEMPLATES["darwin-x64"],
            "linux-arm64":  _HEX_TEMPLATES["linux-arm64"],
            "linux-x64":    _HEX_TEMPLATES["linux-x64"],
        }
    for v in codex_versions:
        result["codex"][v] = {
            "X86_64_PC_WINDOWS_MSVC":  _HEX_TEMPLATES["X86_64_PC_WINDOWS_MSVC"],
            "AARCH64_PC_WINDOWS_MSVC": _HEX_TEMPLATES["AARCH64_PC_WINDOWS_MSVC"],
            "darwin-arm64":            _HEX_TEMPLATES["darwin-arm64"],
            "darwin-x64":              _HEX_TEMPLATES["darwin-x64"],
            "linux-arm64":             _HEX_TEMPLATES["linux-arm64"],
            "linux-x64":               _HEX_TEMPLATES["linux-x64"],
        }
    for v in codex_code_mode_host_versions or []:
        entry = result["codex"].setdefault(v, {})
        for plat in ("darwin-arm64", "darwin-x64", "linux-arm64", "linux-x64"):
            entry[plat + _CODE_MODE_HOST_SUFFIX] = _CODE_MODE_HOST_HEX
    return result


def _mk_releases(entries: list[tuple[str, str, str]]) -> list[dict]:
    """entries: list of (tag_name, published_at, semver_core).  We ignore
    the third value here; it's just for readability at the call site."""
    return [
        {
            "tag_name": tag,
            "name": tag,
            "draft": False,
            "prerelease": False,
            "published_at": published,
        }
        for (tag, published, _semver) in entries
    ]


def _mk_env_file(
    path: Path,
    *,
    claude_singular: str,
    claude_versions: list[str],
    claude_shas: dict[str, dict[str, str]],
    codex_singular: str,
    codex_versions: list[str],
    codex_shas: dict[str, dict[str, str]],
) -> None:
    """Write a minimal toolchain-versions.env matching the shape the update
    script requires: singular pins + plural lists + per-version SHA256 keys
    (grouped below the plural key, sorted by version, X64 before ARM64)."""
    lines: list[str] = []
    lines.append(f"DIY_CODEX_VERSION={codex_singular}")
    lines.append(f"DIY_CODEX_VERSIONS={','.join(codex_versions)}")
    for ver in codex_versions:
        under = ver.replace(".", "_").replace("-", "_")
        for suffix in ("X86_64_PC_WINDOWS_MSVC", "AARCH64_PC_WINDOWS_MSVC"):
            sha = claude_shas.get(ver, {}).get(suffix) or codex_shas.get(ver, {}).get(suffix)
            if sha is None:
                raise TestFailure(f"missing seed sha for codex {ver} {suffix}")
            lines.append(f"CODEX_SHA256_{under}_{suffix}={sha}")
    lines.append("")
    lines.append(f"DIY_CLAUDE_CODE_VERSION={claude_singular}")
    lines.append(f"DIY_CLAUDE_CODE_VERSIONS={','.join(claude_versions)}")
    for ver in claude_versions:
        under = ver.replace(".", "_").replace("-", "_")
        for suffix in ("WIN32_X64", "WIN32_ARM64"):
            sha = claude_shas.get(ver, {}).get(suffix)
            if sha is None:
                raise TestFailure(f"missing seed sha for claude-code {ver} {suffix}")
            lines.append(f"CLAUDE_CODE_SHA256_{under}_{suffix}={sha}")
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def _mk_nix_file(
    path: Path,
    *,
    claude_default: str,
    claude_versions: list[str],
    claude_shas: dict[str, dict[str, str]],
    codex_default: str,
    codex_versions: list[str],
    codex_shas: dict[str, dict[str, str]],
) -> None:
    """Write a minimal agent-versions.nix matching the checked-in shape."""
    codex_targets = {
        "darwin-arm64": "aarch64-apple-darwin",
        "darwin-x64":   "x86_64-apple-darwin",
        "linux-arm64":  "aarch64-unknown-linux-musl",
        "linux-x64":    "x86_64-unknown-linux-musl",
    }
    unix_plats = ("darwin-arm64", "darwin-x64", "linux-arm64", "linux-x64")

    lines: list[str] = []
    lines.append("{")
    lines.append(f'  claude-code-default = "{claude_default}";')
    lines.append("  claude-code = [")
    for v in claude_versions:
        lines.append(f'    "{v}"')
    lines.append("  ];")
    lines.append("")
    lines.append("  claude-code-sha256 = {")
    for v in claude_versions:
        lines.append(f'    "{v}" = {{')
        for plat in unix_plats:
            sha = claude_shas.get(v, {}).get(plat)
            if sha is None:
                raise TestFailure(f"seed sha missing for claude-code {v}/{plat}")
            lines.append(f'      "{plat}" = "{sha}";')
        lines.append("    };")
    lines.append("  };")
    lines.append("")
    lines.append(f'  codex-default = "{codex_default}";')
    lines.append("  codex = [")
    for v in codex_versions:
        lines.append(f'    "{v}"')
    lines.append("  ];")
    lines.append("")
    lines.append("  codex-sources = {")
    for v in codex_versions:
        lines.append(f'    "{v}" = {{')
        for plat in unix_plats:
            sha = codex_shas.get(v, {}).get(plat)
            if sha is None:
                raise TestFailure(f"seed sha missing for codex {v}/{plat}")
            lines.append(f'      "{plat}" = {{')
            lines.append(f'        target = "{codex_targets[plat]}";')
            lines.append(f'        sha256 = "{sha}";')
            lines.append("      };")
        lines.append("    };")
    lines.append("  };")
    lines.append("}")
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def _seed_shas(versions: list[str]) -> dict[str, dict[str, str]]:
    """Seed pre-existing SHAs (env + nix) for versions already in the tree.

    Values must be pure hex — the env-file parser rejects non-hex payloads
    in ``<TOOL>_SHA256_*`` keys.  We fold the version into the hex string
    by hashing it and prefixing with a role-specific tag so each seed is
    both valid hex and distinguishable in diffs.
    """
    import hashlib
    def _hex(role: str, ver: str) -> str:
        raw = hashlib.sha256(f"{role}:{ver}".encode()).hexdigest()
        return raw[:64]

    return {
        v: {
            "WIN32_X64":                 _hex("win-x64", v),
            "WIN32_ARM64":               _hex("win-arm64", v),
            "X86_64_PC_WINDOWS_MSVC":    _hex("codex-x64", v),
            "AARCH64_PC_WINDOWS_MSVC":   _hex("codex-arm64", v),
            "darwin-arm64":              _hex("darwin-arm64", v),
            "darwin-x64":                _hex("darwin-x64", v),
            "linux-arm64":               _hex("linux-arm64", v),
            "linux-x64":                 _hex("linux-x64", v),
        }
        for v in versions
    }


def _write_cache_dir(
    cache_dir: Path,
    *,
    claude_releases: list[dict],
    codex_releases: list[dict],
    claude_versions_needing_hashes: list[str],
    codex_versions_needing_hashes: list[str],
    codex_code_mode_host_versions: list[str] | None = None,
) -> None:
    (cache_dir / "claude-code-releases.json").write_text(
        json.dumps(claude_releases, indent=2), encoding="utf-8"
    )
    (cache_dir / "codex-releases.json").write_text(
        json.dumps(codex_releases, indent=2), encoding="utf-8"
    )
    checksums = _mk_checksums(
        claude_versions_needing_hashes,
        codex_versions_needing_hashes,
        codex_code_mode_host_versions,
    )
    (cache_dir / "checksums.json").write_text(
        json.dumps(checksums, indent=2), encoding="utf-8"
    )


def _run_script(env_file: Path, nix_file: Path, cache_dir: Path) -> subprocess.CompletedProcess:
    return subprocess.run(
        [
            sys.executable, str(SCRIPT),
            "--env-file", str(env_file),
            "--nix-file", str(nix_file),
            "--cache", str(cache_dir),
            "--now", NOW_ISO,
            "--dry-run",
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        check=False,
    )


# ─────────────────────────────────────────────────────────────────────────
# Case 1: Claude Code uses different Windows and Unix artifacts
# ─────────────────────────────────────────────────────────────────────────

def test_claude_artifact_checksums(log_path: Path) -> None:
    """Ensure Nix records raw binary hashes, not GitHub archive hashes."""
    def log(message: str) -> None:
        with log_path.open("a", encoding="utf-8") as handle:
            handle.write(message + "\n")

    spec = importlib.util.spec_from_file_location("update_agent_versions", SCRIPT)
    if spec is None or spec.loader is None:
        raise TestFailure(f"could not load update script from {SCRIPT}")
    update_module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(update_module)

    version = "2.1.220"
    windows_checksums = {
        "WIN32_X64": "1" * 64,
        "WIN32_ARM64": "2" * 64,
    }
    unix_checksums = {
        "darwin-arm64": "3" * 64,
        "darwin-x64": "4" * 64,
        "linux-arm64": "5" * 64,
        "linux-x64": "6" * 64,
    }
    manifest_document = {
        "platforms": {
            platform: {"binary": "claude", "checksum": checksum}
            for platform, checksum in unix_checksums.items()
        }
    }
    sha_sums = "\n".join(
        (
            f"{windows_checksums['WIN32_X64']}  claude-win32-x64.zip",
            f"{windows_checksums['WIN32_ARM64']}  claude-win32-arm64.zip",
        )
    ).encode()
    requested_urls: list[str] = []

    def fake_fetch(url: str, timeout: int = 60) -> bytes | None:
        del timeout
        requested_urls.append(url)
        log(f"fetch {url}")
        if url.endswith(f"/{version}/manifest.json"):
            return json.dumps(manifest_document).encode()
        if url.endswith(f"/v{version}/SHASUMS256.txt"):
            return sha_sums
        if url.endswith(("/SHA256SUMS", "/checksums.txt")):
            return None
        raise TestFailure(f"unexpected artifact download: {url}")

    source = update_module.ChecksumSource(None)
    source._fetch_bytes = fake_fetch
    claude_tool = next(
        tool
        for tool in update_module.TOOLS
        if tool["tool_slug"] == "claude-code"
    )

    for target, expected in unix_checksums.items():
        actual = source.sha256(claude_tool, version, target)
        log(f"{target} expected={expected} actual={actual}")
        if actual != expected:
            raise TestFailure(
                f"{target}: expected raw binary checksum {expected}, got {actual}"
            )
    for target, expected in windows_checksums.items():
        actual = source.sha256(claude_tool, version, target)
        log(f"{target} expected={expected} actual={actual}")
        if actual != expected:
            raise TestFailure(
                f"{target}: expected archive checksum {expected}, got {actual}"
            )

    manifest_url = (
        f"https://downloads.claude.ai/claude-code-releases/{version}/manifest.json"
    )
    if requested_urls.count(manifest_url) != 1:
        raise TestFailure(
            "Claude platform manifest should be fetched once and cached; "
            f"requests were {requested_urls}"
        )
    if any(
        f"/{target}/claude" in url
        for target in unix_checksums
        for url in requested_urls
    ):
        raise TestFailure(
            f"raw binaries should not download when the manifest has checksums: "
            f"{requested_urls}"
        )


# ─────────────────────────────────────────────────────────────────────────
# Case 2: add a new in-window version
# ─────────────────────────────────────────────────────────────────────────

def test_add_new_version() -> None:
    with tempfile.TemporaryDirectory(prefix="ah-update-agents-add-") as tmp:
        tmp_path = Path(tmp)
        cache_dir = tmp_path / "cache"
        cache_dir.mkdir()
        env_file = tmp_path / "toolchain-versions.env"
        nix_file = tmp_path / "agent-versions.nix"

        # Env starts with two claude versions and two codex versions.
        seed_claude_shas = _seed_shas(["2.1.150", "2.1.180"])
        seed_codex_shas = _seed_shas(["0.140.0", "0.144.1"])

        _mk_env_file(
            env_file,
            claude_singular="2.1.180",
            claude_versions=["2.1.150", "2.1.180"],
            claude_shas=seed_claude_shas,
            codex_singular="0.144.1",
            codex_versions=["0.140.0", "0.144.1"],
            codex_shas=seed_codex_shas,
        )
        _mk_nix_file(
            nix_file,
            claude_default="2.1.180",
            claude_versions=["2.1.150", "2.1.180"],
            claude_shas=seed_claude_shas,
            codex_default="0.144.1",
            codex_versions=["0.140.0", "0.144.1"],
            codex_shas=seed_codex_shas,
        )

        # Fixture: two new in-window releases upstream (one per tool),
        # plus the existing versions all in-window.
        _write_cache_dir(
            cache_dir,
            claude_releases=_mk_releases([
                ("v2.1.150", "2026-06-15T00:00:00Z", "2.1.150"),
                ("v2.1.180", "2026-07-01T00:00:00Z", "2.1.180"),
                ("v2.1.201", "2026-07-08T00:00:00Z", "2.1.201"),
            ]),
            codex_releases=_mk_releases([
                ("rust-v0.140.0", "2026-06-15T00:00:00Z", "0.140.0"),
                ("rust-v0.144.1", "2026-07-05T00:00:00Z", "0.144.1"),
                ("rust-v0.150.0", "2026-07-09T00:00:00Z", "0.150.0"),
            ]),
            claude_versions_needing_hashes=["2.1.201"],
            codex_versions_needing_hashes=["0.150.0"],
        )

        result = _run_script(env_file, nix_file, cache_dir)
        if result.returncode != 2:
            raise TestFailure(
                f"expected exit code 2 (changes made), got {result.returncode}\n"
                f"stdout={result.stdout!r}\nstderr={result.stderr!r}"
            )

        expected_claude_line = (
            "+DIY_CLAUDE_CODE_VERSIONS=2.1.150,2.1.180,2.1.201"
        )
        expected_codex_line = (
            "+DIY_CODEX_VERSIONS=0.140.0,0.144.1,0.150.0"
        )
        expected_new_claude_sha = (
            "+CLAUDE_CODE_SHA256_2_1_201_WIN32_X64="
            + _HEX_TEMPLATES["WIN32_X64"]
        )
        expected_new_codex_sha = (
            "+CODEX_SHA256_0_150_0_X86_64_PC_WINDOWS_MSVC="
            + _HEX_TEMPLATES["X86_64_PC_WINDOWS_MSVC"]
        )

        for expected in (
            expected_claude_line,
            expected_codex_line,
            expected_new_claude_sha,
            expected_new_codex_sha,
        ):
            if expected not in result.stdout:
                raise TestFailure(
                    f"expected line missing from diff:\nwant {expected!r}\n"
                    f"stdout=\n{result.stdout}"
                )

        # Nix mirror also updated.
        if '+    "2.1.201"' not in result.stdout:
            raise TestFailure(
                f'nix claude-code list missing 2.1.201 addition:\n{result.stdout}'
            )
        if '+    "0.150.0"' not in result.stdout:
            raise TestFailure(
                f'nix codex list missing 0.150.0 addition:\n{result.stdout}'
            )

        # Ensure files were NOT actually mutated (dry-run).
        env_after = env_file.read_text(encoding="utf-8")
        if "2.1.201" in env_after or "0.150.0" in env_after:
            raise TestFailure("dry-run mutated the env file")


# ─────────────────────────────────────────────────────────────────────────
# Case 2: drop an out-of-window version
# ─────────────────────────────────────────────────────────────────────────

def test_drop_out_of_window() -> None:
    with tempfile.TemporaryDirectory(prefix="ah-update-agents-drop-") as tmp:
        tmp_path = Path(tmp)
        cache_dir = tmp_path / "cache"
        cache_dir.mkdir()
        env_file = tmp_path / "toolchain-versions.env"
        nix_file = tmp_path / "agent-versions.nix"

        # Env carries a stale version (2.1.100) plus two in-window ones.
        seed_claude_shas = _seed_shas(["2.1.100", "2.1.150", "2.1.180"])
        seed_codex_shas = _seed_shas(["0.140.0", "0.144.1"])

        _mk_env_file(
            env_file,
            claude_singular="2.1.180",           # NOT the stale one — that's case 3
            claude_versions=["2.1.100", "2.1.150", "2.1.180"],
            claude_shas=seed_claude_shas,
            codex_singular="0.144.1",
            codex_versions=["0.140.0", "0.144.1"],
            codex_shas=seed_codex_shas,
        )
        _mk_nix_file(
            nix_file,
            claude_default="2.1.180",
            claude_versions=["2.1.100", "2.1.150", "2.1.180"],
            claude_shas=seed_claude_shas,
            codex_default="0.144.1",
            codex_versions=["0.140.0", "0.144.1"],
            codex_shas=seed_codex_shas,
        )

        # Fixture: 2.1.100 published FAR in the past; nothing new upstream.
        _write_cache_dir(
            cache_dir,
            claude_releases=_mk_releases([
                ("v2.1.100", "2026-03-01T00:00:00Z", "2.1.100"),  # out-of-window
                ("v2.1.150", "2026-06-15T00:00:00Z", "2.1.150"),
                ("v2.1.180", "2026-07-01T00:00:00Z", "2.1.180"),
            ]),
            codex_releases=_mk_releases([
                ("rust-v0.140.0", "2026-06-15T00:00:00Z", "0.140.0"),
                ("rust-v0.144.1", "2026-07-05T00:00:00Z", "0.144.1"),
            ]),
            claude_versions_needing_hashes=[],  # nothing added
            codex_versions_needing_hashes=[],
        )

        result = _run_script(env_file, nix_file, cache_dir)
        if result.returncode != 2:
            raise TestFailure(
                f"expected exit code 2 (changes made), got {result.returncode}\n"
                f"stdout={result.stdout!r}\nstderr={result.stderr!r}"
            )

        # 2.1.100 should be gone from the plural list, from _SHA256_ entries,
        # and from nix/agent-versions.nix (list AND sha attrset).
        if "-DIY_CLAUDE_CODE_VERSIONS=2.1.100,2.1.150,2.1.180" not in result.stdout:
            raise TestFailure(
                f"expected old versions line missing:\n{result.stdout}"
            )
        if "+DIY_CLAUDE_CODE_VERSIONS=2.1.150,2.1.180" not in result.stdout:
            raise TestFailure(
                f"expected new versions line missing:\n{result.stdout}"
            )
        if "-CLAUDE_CODE_SHA256_2_1_100_WIN32_X64=" not in result.stdout:
            raise TestFailure(
                f"expected _SHA256_ removal missing for 2.1.100 WIN32_X64:\n{result.stdout}"
            )
        if "-CLAUDE_CODE_SHA256_2_1_100_WIN32_ARM64=" not in result.stdout:
            raise TestFailure(
                f"expected _SHA256_ removal missing for 2.1.100 WIN32_ARM64:\n{result.stdout}"
            )
        if '-    "2.1.100"' not in result.stdout:
            raise TestFailure(
                f'nix list should have 2.1.100 removed:\n{result.stdout}'
            )
        if '-    "2.1.100" = {' not in result.stdout:
            raise TestFailure(
                f'nix claude-code-sha256 should have 2.1.100 attrset removed:\n{result.stdout}'
            )


# ─────────────────────────────────────────────────────────────────────────
# Case 3: singular pin outside the window
# ─────────────────────────────────────────────────────────────────────────

def test_singular_pin_outside_window() -> None:
    with tempfile.TemporaryDirectory(prefix="ah-update-agents-pin-") as tmp:
        tmp_path = Path(tmp)
        cache_dir = tmp_path / "cache"
        cache_dir.mkdir()
        env_file = tmp_path / "toolchain-versions.env"
        nix_file = tmp_path / "agent-versions.nix"

        seed_claude_shas = _seed_shas(["2.1.100", "2.1.150", "2.1.180"])
        seed_codex_shas = _seed_shas(["0.140.0", "0.144.1"])

        _mk_env_file(
            env_file,
            claude_singular="2.1.100",           # STALE pin
            claude_versions=["2.1.100", "2.1.150", "2.1.180"],
            claude_shas=seed_claude_shas,
            codex_singular="0.144.1",
            codex_versions=["0.140.0", "0.144.1"],
            codex_shas=seed_codex_shas,
        )
        _mk_nix_file(
            nix_file,
            claude_default="2.1.100",
            claude_versions=["2.1.100", "2.1.150", "2.1.180"],
            claude_shas=seed_claude_shas,
            codex_default="0.144.1",
            codex_versions=["0.140.0", "0.144.1"],
            codex_shas=seed_codex_shas,
        )

        _write_cache_dir(
            cache_dir,
            claude_releases=_mk_releases([
                ("v2.1.100", "2026-03-01T00:00:00Z", "2.1.100"),  # stale
                ("v2.1.150", "2026-06-15T00:00:00Z", "2.1.150"),
                ("v2.1.180", "2026-07-01T00:00:00Z", "2.1.180"),
            ]),
            codex_releases=_mk_releases([
                ("rust-v0.140.0", "2026-06-15T00:00:00Z", "0.140.0"),
                ("rust-v0.144.1", "2026-07-05T00:00:00Z", "0.144.1"),
            ]),
            claude_versions_needing_hashes=[],
            codex_versions_needing_hashes=[],
        )

        env_before = env_file.read_text(encoding="utf-8")
        nix_before = nix_file.read_text(encoding="utf-8")

        result = _run_script(env_file, nix_file, cache_dir)
        if result.returncode != 3:
            raise TestFailure(
                f"expected exit code 3 (stale singular pin), got {result.returncode}\n"
                f"stdout={result.stdout!r}\nstderr={result.stderr!r}"
            )

        if "WARNING:" not in result.stderr:
            raise TestFailure(
                f"expected WARNING message on stderr; got: {result.stderr!r}"
            )
        if "DIY_CLAUDE_CODE_VERSION=2.1.100" not in result.stderr:
            raise TestFailure(
                f"expected the offending pin key/value in the warning:\n{result.stderr}"
            )

        # Files must not be touched even without --dry-run semantics — the
        # WARNING branch always leaves them untouched.
        env_after = env_file.read_text(encoding="utf-8")
        nix_after = nix_file.read_text(encoding="utf-8")
        if env_after != env_before:
            raise TestFailure("env file was modified despite stale singular pin")
        if nix_after != nix_before:
            raise TestFailure("nix file was modified despite stale singular pin")


# ─────────────────────────────────────────────────────────────────────────
# Case 4: idempotence
# ─────────────────────────────────────────────────────────────────────────

def test_idempotence() -> None:
    with tempfile.TemporaryDirectory(prefix="ah-update-agents-idem-") as tmp:
        tmp_path = Path(tmp)
        cache_dir = tmp_path / "cache"
        cache_dir.mkdir()
        env_file = tmp_path / "toolchain-versions.env"
        nix_file = tmp_path / "agent-versions.nix"

        seed_claude_shas = _seed_shas(["2.1.150", "2.1.180"])
        seed_codex_shas = _seed_shas(["0.140.0", "0.144.1"])

        _mk_env_file(
            env_file,
            claude_singular="2.1.180",
            claude_versions=["2.1.150", "2.1.180"],
            claude_shas=seed_claude_shas,
            codex_singular="0.144.1",
            codex_versions=["0.140.0", "0.144.1"],
            codex_shas=seed_codex_shas,
        )
        _mk_nix_file(
            nix_file,
            claude_default="2.1.180",
            claude_versions=["2.1.150", "2.1.180"],
            claude_shas=seed_claude_shas,
            codex_default="0.144.1",
            codex_versions=["0.140.0", "0.144.1"],
            codex_shas=seed_codex_shas,
        )

        # Fixture: env + nix already match the in-window set.
        _write_cache_dir(
            cache_dir,
            claude_releases=_mk_releases([
                ("v2.1.150", "2026-06-15T00:00:00Z", "2.1.150"),
                ("v2.1.180", "2026-07-01T00:00:00Z", "2.1.180"),
            ]),
            codex_releases=_mk_releases([
                ("rust-v0.140.0", "2026-06-15T00:00:00Z", "0.140.0"),
                ("rust-v0.144.1", "2026-07-05T00:00:00Z", "0.144.1"),
            ]),
            claude_versions_needing_hashes=[],
            codex_versions_needing_hashes=[],
        )

        env_before = env_file.read_text(encoding="utf-8")
        nix_before = nix_file.read_text(encoding="utf-8")

        # First run: should be a no-op.
        result_a = _run_script(env_file, nix_file, cache_dir)
        if result_a.returncode != 0:
            raise TestFailure(
                f"first run: expected exit code 0 (no-op), got {result_a.returncode}\n"
                f"stdout={result_a.stdout!r}\nstderr={result_a.stderr!r}"
            )
        if "No changes" not in result_a.stdout:
            raise TestFailure(
                f'first run: expected "No changes" sentinel, got:\n{result_a.stdout}'
            )

        # Second run: still a no-op, files unchanged.
        result_b = _run_script(env_file, nix_file, cache_dir)
        if result_b.returncode != 0:
            raise TestFailure(
                f"second run: expected exit code 0, got {result_b.returncode}"
            )

        if env_file.read_text(encoding="utf-8") != env_before:
            raise TestFailure("idempotence: env file changed on a no-op run")
        if nix_file.read_text(encoding="utf-8") != nix_before:
            raise TestFailure("idempotence: nix file changed on a no-op run")


# ─────────────────────────────────────────────────────────────────────────
# Case 6: codex's optional Code Mode host asset
# ─────────────────────────────────────────────────────────────────────────

def test_codex_code_mode_host() -> None:
    """`code-mode-host-sha256` is recorded only for releases that publish it.

    Regression test for the dev-shell failure "Code Mode is unavailable
    because failed to spawn code-mode host": codex resolves a sibling
    `codex-code-mode-host` binary, shipped as a separate release asset that
    older releases lack, so the digest has to be both recorded and optional.
    """
    with tempfile.TemporaryDirectory(prefix="ah-update-agents-cmh-") as tmp:
        tmp_path = Path(tmp)
        cache_dir = tmp_path / "cache"
        cache_dir.mkdir()
        env_file = tmp_path / "toolchain-versions.env"
        nix_file = tmp_path / "agent-versions.nix"

        seed_claude_shas = _seed_shas(["2.1.180"])
        seed_codex_shas = _seed_shas(["0.140.0", "0.144.1"])

        _mk_env_file(
            env_file,
            claude_singular="2.1.180",
            claude_versions=["2.1.180"],
            claude_shas=seed_claude_shas,
            codex_singular="0.144.1",
            codex_versions=["0.140.0", "0.144.1"],
            codex_shas=seed_codex_shas,
        )
        # The seeded nix tree predates the attribute entirely, so this also
        # covers backfilling versions that were recorded without it.
        _mk_nix_file(
            nix_file,
            claude_default="2.1.180",
            claude_versions=["2.1.180"],
            claude_shas=seed_claude_shas,
            codex_default="0.144.1",
            codex_versions=["0.140.0", "0.144.1"],
            codex_shas=seed_codex_shas,
        )

        _write_cache_dir(
            cache_dir,
            claude_releases=_mk_releases([
                ("v2.1.180", "2026-07-01T00:00:00Z", "2.1.180"),
            ]),
            codex_releases=_mk_releases([
                ("rust-v0.140.0", "2026-06-15T00:00:00Z", "0.140.0"),
                ("rust-v0.144.1", "2026-07-05T00:00:00Z", "0.144.1"),
                ("rust-v0.150.0", "2026-07-09T00:00:00Z", "0.150.0"),
            ]),
            claude_versions_needing_hashes=[],
            codex_versions_needing_hashes=["0.150.0"],
            # 0.140.0 predates the Code Mode host; the other two ship it.
            codex_code_mode_host_versions=["0.144.1", "0.150.0"],
        )

        result = subprocess.run(
            [
                sys.executable, str(SCRIPT),
                "--env-file", str(env_file),
                "--nix-file", str(nix_file),
                "--cache", str(cache_dir),
                "--now", NOW_ISO,
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            check=False,
        )
        if result.returncode != 2:
            raise TestFailure(
                f"expected exit code 2 (changes made), got {result.returncode}\n"
                f"stdout={result.stdout!r}\nstderr={result.stderr!r}"
            )

        spec = importlib.util.spec_from_file_location("update_agent_versions", SCRIPT)
        if spec is None or spec.loader is None:
            raise TestFailure(f"could not load update script from {SCRIPT}")
        update_module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(update_module)
        key = update_module.CODEX_CODE_MODE_HOST_NIX_KEY

        nix_text = nix_file.read_text(encoding="utf-8")
        start, end, _indent = update_module._find_nix_attrset(nix_text, "codex-sources")
        body = nix_text[nix_text.find("{", start) + 1:end - 2]
        entries = update_module._parse_existing_codex_sources(body)

        for version in ("0.144.1", "0.150.0"):
            block = entries.get(version)
            if block is None:
                raise TestFailure(f"codex-sources lost {version}:\n{nix_text}")
            for plat, platform_entry in block.items():
                if platform_entry.get(key) != _CODE_MODE_HOST_HEX:
                    raise TestFailure(
                        f"codex {version}/{plat}: expected {key}="
                        f"{_CODE_MODE_HOST_HEX}, got {platform_entry.get(key)!r}"
                    )
                # The main artifact digest must not be confused with it.
                if platform_entry["sha256"] == _CODE_MODE_HOST_HEX:
                    raise TestFailure(
                        f"codex {version}/{plat}: sha256 picked up the "
                        "code-mode-host digest"
                    )

        for plat, platform_entry in entries["0.140.0"].items():
            if key in platform_entry:
                raise TestFailure(
                    f"codex 0.140.0/{plat}: {key} recorded for a release that "
                    "does not publish the asset"
                )

        # Re-running must round-trip the new attribute rather than re-adding
        # or dropping it.
        rerun = _run_script(env_file, nix_file, cache_dir)
        if rerun.returncode != 0 or "No changes" not in rerun.stdout:
            raise TestFailure(
                "expected a clean no-op re-run, got exit "
                f"{rerun.returncode}\nstdout={rerun.stdout}\nstderr={rerun.stderr}"
            )


# ─────────────────────────────────────────────────────────────────────────
# Case 7: the stale-pin warning renders for every tool shape
# ─────────────────────────────────────────────────────────────────────────

def test_stale_pin_warning_covers_every_tool() -> None:
    """The "page a human" message must not crash on npm-channel tools.

    gemini/qwen/copilot have no un-versioned ``<TOOL>_SHA256_<TARGET>`` env
    keys, so referencing ``env_sha_prefix`` unconditionally raised
    ``KeyError`` and aborted the run precisely when it needed to warn.
    """
    sys.path.insert(0, str(REPO_ROOT / "scripts"))
    from agent_versions_common import TOOLS  # noqa: PLC0415

    spec = importlib.util.spec_from_file_location("update_agent_versions", SCRIPT)
    if spec is None or spec.loader is None:
        raise TestFailure(f"could not load update script from {SCRIPT}")
    update_module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(update_module)

    for tool in TOOLS:
        message = update_module.stale_pin_warning(tool, "9.9.9", 60)
        for expected in (
            "WARNING:",
            tool["singular_env_key"],
            tool["tool_slug"],
            tool["nix_default_key"],
            "9.9.9",
        ):
            if expected not in message:
                raise TestFailure(
                    f"{tool['tool_slug']}: warning omits {expected!r}: {message}"
                )
        prefix = tool.get("env_sha_prefix")
        if prefix and f"{prefix}_<TARGET>" not in message:
            raise TestFailure(
                f"{tool['tool_slug']}: warning omits the env SHA hint: {message}"
            )
        if not prefix and "_<TARGET>" in message:
            raise TestFailure(
                f"{tool['tool_slug']}: warning names env SHA keys it has none of: "
                f"{message}"
            )


# ─────────────────────────────────────────────────────────────────────────
# Case 8: transient GitHub failures are retried, 404s are not
# ─────────────────────────────────────────────────────────────────────────

def test_github_retries_transient_failures() -> None:
    """openai/codex's release feed is large enough to 504 intermittently."""
    import http.client  # noqa: PLC0415
    import io  # noqa: PLC0415
    import urllib.error  # noqa: PLC0415
    import urllib.request  # noqa: PLC0415

    sys.path.insert(0, str(REPO_ROOT / "scripts"))
    import agent_versions_common as common  # noqa: PLC0415

    class _Response(io.BytesIO):
        def __enter__(self):
            return self

        def __exit__(self, *_exc):
            self.close()
            return False

    def _make_urlopen(statuses: list[int]):
        attempts: list[str] = []

        def _urlopen(req, timeout=None):  # noqa: ARG001
            attempts.append(req.full_url)
            if len(attempts) <= len(statuses):
                raise urllib.error.HTTPError(
                    req.full_url, statuses[len(attempts) - 1], "boom", {}, None
                )
            return _Response(b'[{"tag_name": "v1.2.3"}]')

        return _urlopen, attempts

    slept: list[float] = []
    original = urllib.request.urlopen
    try:
        # Two transient failures, then success.
        urlopen, attempts = _make_urlopen([504, 502])
        urllib.request.urlopen = urlopen
        payload = common.urlopen_json_with_retry(
            "https://api.github.com/x", common.github_headers(), sleep=slept.append
        )
        if payload != [{"tag_name": "v1.2.3"}]:
            raise TestFailure(f"unexpected payload after retry: {payload!r}")
        if len(attempts) != 3:
            raise TestFailure(f"expected 3 attempts, got {len(attempts)}")
        if len(slept) != 2:
            raise TestFailure(f"expected 2 backoff sleeps, got {slept!r}")

        # A 404 is a real answer, not a blip: no retries.
        urlopen, attempts = _make_urlopen([404])
        urllib.request.urlopen = urlopen
        try:
            common.urlopen_json_with_retry(
                "https://api.github.com/x", common.github_headers(), sleep=slept.append
            )
        except urllib.error.HTTPError as exc:
            if exc.code != 404:
                raise TestFailure(f"expected the 404 to propagate, got {exc.code}")
        else:
            raise TestFailure("expected the 404 to propagate")
        if len(attempts) != 1:
            raise TestFailure(f"404 must not be retried, got {len(attempts)} attempts")

        # A body that dies mid-read. The headers were fine, so no HTTPError is
        # ever raised: the failure surfaces out of json.load as an
        # IncompleteRead (or a reset / timeout on the socket), none of which
        # are URLError subclasses. openai/codex's ~29 MB feed did this twice in
        # four local runs of the daily job and a plain re-run succeeded both
        # times, so each of these has to be retried like any other blip.
        for error in (
            http.client.IncompleteRead(b"[{\"tag_name\"", 4096),
            http.client.RemoteDisconnected("remote end closed connection"),
            ConnectionResetError("connection reset by peer"),
            TimeoutError("timed out"),
        ):
            raised: list[int] = []

            def _urlopen(req, timeout=None, _error=error, _raised=raised):  # noqa: ARG001
                _raised.append(1)
                if len(_raised) == 1:
                    raise _error
                return _Response(b'[{"tag_name": "v1.2.3"}]')

            urllib.request.urlopen = _urlopen
            payload = common.urlopen_json_with_retry(
                "https://api.github.com/x", common.github_headers(), sleep=slept.append
            )
            if payload != [{"tag_name": "v1.2.3"}]:
                raise TestFailure(
                    f"{type(error).__name__} not retried to success: {payload!r}"
                )
            if len(raised) != 2:
                raise TestFailure(
                    f"{type(error).__name__}: expected one retry, got "
                    f"{len(raised)} attempts"
                )

        # ...but a body that simply is not JSON is a real answer, not a blip:
        # retrying it would turn a broken endpoint into four slow failures and
        # hide what actually came back.
        malformed: list[int] = []

        def _urlopen_malformed(req, timeout=None):  # noqa: ARG001
            malformed.append(1)
            return _Response(b"<html>not json</html>")

        urllib.request.urlopen = _urlopen_malformed
        try:
            common.urlopen_json_with_retry(
                "https://api.github.com/x", common.github_headers(), sleep=slept.append
            )
        except json.JSONDecodeError:
            pass
        else:
            raise TestFailure("expected the malformed body to propagate")
        if len(malformed) != 1:
            raise TestFailure(
                f"a malformed body must not be retried, got {len(malformed)} attempts"
            )
    finally:
        urllib.request.urlopen = original

    # The token, when present, must be sent to the GitHub API.
    saved = {k: os.environ.get(k) for k in ("GITHUB_TOKEN", "GH_TOKEN")}
    try:
        os.environ.pop("GH_TOKEN", None)
        os.environ["GITHUB_TOKEN"] = "sekrit"
        if common.github_headers().get("Authorization") != "Bearer sekrit":
            raise TestFailure("GITHUB_TOKEN not forwarded to the GitHub API")
        os.environ.pop("GITHUB_TOKEN")
        if "Authorization" in common.github_headers():
            raise TestFailure("Authorization header set without a token")
    finally:
        for key, value in saved.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value


# ─────────────────────────────────────────────────────────────────────────
# Case 9: the shared platform-sha renderer honours each tool's vocabulary
# ─────────────────────────────────────────────────────────────────────────

def test_platform_sha_attrset_is_not_claude_specific() -> None:
    """grok/cursor reuse claude-code's attrset shape, not its attribute name.

    The renderer used to hardcode ``claude-code-sha256`` and claude-code's
    four platform slugs, so rebuilding ``grok-sha256`` (xAI keys its downloads
    ``linux-x86_64``/``macos-aarch64``) crashed — and would have renamed the
    attribute had it not.
    """
    sys.path.insert(0, str(REPO_ROOT / "scripts"))
    from agent_versions_common import GROK_PLATFORMS, grok_version_key  # noqa: PLC0415

    spec = importlib.util.spec_from_file_location("update_agent_versions", SCRIPT)
    if spec is None or spec.loader is None:
        raise TestFailure(f"could not load update script from {SCRIPT}")
    update_module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(update_module)

    grok_entries = {
        "1.0.30": {plat: f"{i}a" + "0" * 62 for i, plat in enumerate(GROK_PLATFORMS)},
        "1.0.29": {plat: f"{i}b" + "0" * 62 for i, plat in enumerate(GROK_PLATFORMS)},
    }
    rendered = update_module._rebuild_platform_sha_attrset(
        "  ",
        grok_entries,
        nix_key="grok-sha256",
        platforms=GROK_PLATFORMS,
        sort_key=grok_version_key,
    )
    if "claude-code-sha256" in rendered:
        raise TestFailure(f"grok attrset rendered under claude's name:\n{rendered}")
    if not rendered.startswith("  grok-sha256 = {"):
        raise TestFailure(f"grok attrset has the wrong header:\n{rendered}")
    for plat in GROK_PLATFORMS:
        if f'"{plat}" = "' not in rendered:
            raise TestFailure(f"grok attrset omits platform {plat}:\n{rendered}")
    if rendered.index('"1.0.29"') > rendered.index('"1.0.30"'):
        raise TestFailure(f"grok versions are not sorted ascending:\n{rendered}")

    # Round-trips through the parser the update path reads it back with.
    reparsed = update_module._parse_existing_claude_sha(rendered)
    if reparsed != grok_entries:
        raise TestFailure(f"grok attrset does not round-trip: {reparsed!r}")

    # The claude-code defaults still apply when no overrides are passed.
    claude_entries = {
        "2.1.272": {plat: "ab" + "0" * 62 for plat in update_module.CLAUDE_SHA_PLATFORMS}
    }
    claude_rendered = update_module._rebuild_platform_sha_attrset("  ", claude_entries)
    if not claude_rendered.startswith("  claude-code-sha256 = {"):
        raise TestFailure(f"claude-code attrset regressed:\n{claude_rendered}")


def main() -> int:
    LOG_DIR.mkdir(parents=True, exist_ok=True)
    log_path = LOG_DIR / (
        f"update-agent-versions-claude-artifacts-{os.getpid()}-{time.time_ns()}.log"
    )
    try:
        test_claude_artifact_checksums(log_path)
    except Exception:
        size = log_path.stat().st_size if log_path.exists() else 0
        print(f"log={log_path} size={size}", file=sys.stderr)
        raise
    test_add_new_version()
    test_drop_out_of_window()
    test_singular_pin_outside_window()
    test_idempotence()
    test_codex_code_mode_host()
    test_stale_pin_warning_covers_every_tool()
    test_github_retries_transient_failures()
    test_platform_sha_attrset_is_not_claude_specific()
    print("ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
