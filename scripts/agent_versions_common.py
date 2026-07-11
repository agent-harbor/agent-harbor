# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
Shared discovery helpers for the M1/M8 "keep claude-code + codex version
lists current" toolchain.

Two scripts consume this module:

  * ``scripts/discover-agent-versions.py`` (M1) — the READ half: emits a
    proposed diff against ``toolchain-versions.env`` when new releases land
    in the rolling 60-day window.
  * ``scripts/update-agent-versions.py`` (M8) — the WRITE half: applies the
    diff to both ``toolchain-versions.env`` and ``nix/agent-versions.nix``,
    downloads / verifies per-target archives, and computes SHA256s.

The two scripts share the "what does GitHub say?" and "how do we parse a
version?" logic verbatim; putting it here keeps them in lock-step. The
discover script's filename retains its ``scripts/discover-agent-versions.py``
hyphenated shape (backwards-compat with pre-existing test files and doc
links); the shared logic lives in this underscore-named module so both
callers can plain ``import`` it.
"""

from __future__ import annotations

import json
import re
import urllib.request
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Iterable, List, Sequence, Tuple

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_ENV_FILE = REPO_ROOT / "scripts" / "windows-devenv" / "toolchain-versions.env"
DEFAULT_NIX_FILE = REPO_ROOT / "nix" / "agent-versions.nix"

# "Last two months" on a rolling basis (see the milestone doc's rolling policy).
WINDOW_DAYS = 60

# Extract a `MAJOR.MINOR.PATCH` (or `.BUILD`) from a release tag.  Deliberately
# permissive so it matches:
#   * `v2.1.143`            (claude-code)
#   * `2.1.143`             (bare)
#   * `rust-v0.131.0`       (codex monorepo tag)
#   * `codex-cli/v0.131.0`  (hypothetical scoped tag)
# Prereleases are additionally filtered by the `prerelease: true` flag upstream.
_TAG_VERSION_RE = re.compile(r"(?:^|[-/])v?(\d+\.\d+\.\d+(?:\.\d+)?)$")


# Tools we track.  Each entry is (env_key, releases_url, cache_filename,
# tool_slug, nix_key, windows_targets, unix_targets).
#
# * env_key: the plural DIY_*_VERSIONS key in toolchain-versions.env.
# * releases_url: the GitHub Releases API URL for the upstream repo.
# * cache_filename: the local snapshot used by --cache <dir> mode.
# * tool_slug: the string used in agent-requests/, nix attributes, and the
#   *_SHA256_* env-key prefix (uppercased-with-underscores in env, kebab in nix).
# * nix_key: the Nix attrset key for the plural list (kebab-case).
# * windows_targets: list of (env_target_suffix, arch_tag) used to build
#   toolchain-versions.env's per-version SHA256 keys and download URLs.
#   For claude-code: WIN32_X64 → asset "claude-win32-x64.zip"; WIN32_ARM64 →
#   asset "claude-win32-arm64.zip".
#   For codex: X86_64_PC_WINDOWS_MSVC → asset "codex-x86_64-pc-windows-msvc.exe.zip"
#   and its aarch64 sibling.
# * unix_targets: list of (nix_platform, unix_target_triple) used to build
#   nix/agent-versions.nix per-version SHA256 entries.
#   For claude-code the nix entries are indexed by platform only.
#   For codex each entry additionally records the rust target triple.
TOOLS: List[dict] = [
    {
        "env_key": "DIY_CLAUDE_CODE_VERSIONS",
        "singular_env_key": "DIY_CLAUDE_CODE_VERSION",
        "releases_url": "https://api.github.com/repos/anthropics/claude-code/releases?per_page=100",
        "cache_filename": "claude-code-releases.json",
        "tool_slug": "claude-code",
        "env_sha_prefix": "CLAUDE_CODE_SHA256",
        "nix_list_key": "claude-code",
        "nix_default_key": "claude-code-default",
        "nix_sha_key": "claude-code-sha256",
        "download_url_template": (
            "https://github.com/anthropics/claude-code/releases/download/v{version}/{asset}"
        ),
        # (env_key_suffix, asset_infix used in filename)
        "windows_targets": [
            ("WIN32_X64", "win32-x64"),
            ("WIN32_ARM64", "win32-arm64"),
        ],
        # nix targets are opaque strings for claude-code (no rust triple)
        "unix_targets": ["darwin-arm64", "darwin-x64", "linux-arm64", "linux-x64"],
    },
    {
        "env_key": "DIY_CODEX_VERSIONS",
        "singular_env_key": "DIY_CODEX_VERSION",
        "releases_url": "https://api.github.com/repos/openai/codex/releases?per_page=100",
        "cache_filename": "codex-releases.json",
        "tool_slug": "codex",
        "env_sha_prefix": "CODEX_SHA256",
        "nix_list_key": "codex",
        "nix_default_key": "codex-default",
        "nix_sha_key": "codex-sources",
        "download_url_template": (
            "https://github.com/openai/codex/releases/download/rust-v{version}/{asset}"
        ),
        "windows_targets": [
            ("X86_64_PC_WINDOWS_MSVC", "x86_64-pc-windows-msvc"),
            ("AARCH64_PC_WINDOWS_MSVC", "aarch64-pc-windows-msvc"),
        ],
        # Codex nix entries carry both the rust target triple and the sha256.
        # nix_platform -> rust target triple.
        "unix_targets": {
            "darwin-arm64": "aarch64-apple-darwin",
            "darwin-x64": "x86_64-apple-darwin",
            "linux-arm64": "aarch64-unknown-linux-musl",
            "linux-x64": "x86_64-unknown-linux-musl",
        },
    },
]


def parse_iso8601(text: str) -> datetime:
    """Parse an ISO8601 UTC timestamp (accepts trailing 'Z')."""
    if text.endswith("Z"):
        text = text[:-1] + "+00:00"
    dt = datetime.fromisoformat(text)
    if dt.tzinfo is None:
        dt = dt.replace(tzinfo=timezone.utc)
    return dt


def extract_version(tag: str) -> str | None:
    """Extract a semver core from a release tag; return None if no match."""
    match = _TAG_VERSION_RE.search(tag)
    if match:
        return match.group(1)
    return None


def semver_key(version: str) -> Tuple[int, ...]:
    """Return a numeric sort key for a dotted version string."""
    try:
        return tuple(int(part) for part in version.split("."))
    except ValueError:
        # Best-effort: non-numeric segments sort last.
        return tuple(9_999_999 for _ in version.split("."))


def fetch_releases(url: str, timeout: int = 30) -> list[dict]:
    """Fetch the raw GitHub Releases payload for a repo."""
    req = urllib.request.Request(
        url,
        headers={
            "Accept": "application/vnd.github+json",
            "User-Agent": "agent-harbor discover-agent-versions",
        },
    )
    with urllib.request.urlopen(req, timeout=timeout) as response:
        return json.load(response)


def load_cached_releases(cache_dir: Path, filename: str) -> list[dict]:
    """Load a cached Releases JSON snapshot from disk."""
    path = cache_dir / filename
    with path.open("r", encoding="utf-8") as handle:
        return json.load(handle)


def discover_recent_versions(
    releases: Iterable[dict],
    now: datetime,
    window_days: int = WINDOW_DAYS,
) -> list[str]:
    """
    Return sorted versions from releases published within the last
    `window_days`.  Drafts and prereleases are excluded.  Tags that don't
    match the semver regex are silently skipped so a `nightly-<date>` or
    similar off-schema tag doesn't derail the run.
    """
    cutoff = now - timedelta(days=window_days)
    found: set[str] = set()
    for release in releases:
        if release.get("draft") or release.get("prerelease"):
            continue
        published_at = release.get("published_at")
        if not published_at:
            continue
        try:
            published = parse_iso8601(published_at)
        except ValueError:
            continue
        if published < cutoff:
            continue
        tag = release.get("tag_name") or ""
        version = extract_version(tag)
        if version:
            found.add(version)
    return sorted(found, key=semver_key)


def classify_release_versions(
    releases: Iterable[dict],
    now: datetime,
    window_days: int = WINDOW_DAYS,
) -> Tuple[list[str], list[str]]:
    """
    Return (in_window, out_of_window) version lists.  A version whose
    publish_at cannot be determined is treated as "unknown" and appears
    in NEITHER list.  This matters for the M8 update path: only versions
    we can PROVE are out-of-window should be dropped from the plural
    list — anything else stays put.
    """
    cutoff = now - timedelta(days=window_days)
    in_window: set[str] = set()
    out_of_window: set[str] = set()
    for release in releases:
        if release.get("draft") or release.get("prerelease"):
            continue
        published_at = release.get("published_at")
        if not published_at:
            continue
        try:
            published = parse_iso8601(published_at)
        except ValueError:
            continue
        tag = release.get("tag_name") or ""
        version = extract_version(tag)
        if not version:
            continue
        if published >= cutoff:
            in_window.add(version)
        else:
            out_of_window.add(version)
    return (
        sorted(in_window, key=semver_key),
        sorted(out_of_window, key=semver_key),
    )


def read_env_file(env_path: Path) -> list[str]:
    """Return the raw lines of an env file, preserving line endings."""
    return env_path.read_text(encoding="utf-8").splitlines(keepends=True)


def parse_versions_list(env_lines: Sequence[str], key: str) -> list[str]:
    """Extract the comma-separated version list for `key` from env lines."""
    prefix = f"{key}="
    for line in env_lines:
        stripped = line.lstrip()
        if stripped.startswith("#") or not stripped.strip():
            continue
        stripped = stripped.rstrip("\r\n").strip()
        if stripped.startswith(prefix):
            value = stripped[len(prefix):].strip()
            if not value:
                return []
            return [v.strip() for v in value.split(",") if v.strip()]
    return []


def parse_env_scalar(env_lines: Sequence[str], key: str) -> str | None:
    """Extract the scalar value for `key` from env lines (or None)."""
    prefix = f"{key}="
    for line in env_lines:
        stripped = line.lstrip()
        if stripped.startswith("#") or not stripped.strip():
            continue
        stripped = stripped.rstrip("\r\n").strip()
        if stripped.startswith(prefix):
            return stripped[len(prefix):].strip()
    return None


def update_env_lines(
    env_lines: Sequence[str],
    key: str,
    new_versions: Sequence[str],
) -> list[str]:
    """Return env_lines with `key`'s value replaced by comma-joined new_versions."""
    prefix = f"{key}="
    for idx, line in enumerate(env_lines):
        stripped = line.rstrip("\r\n").lstrip()
        if stripped.startswith("#"):
            continue
        if stripped.startswith(prefix):
            trailing = ""
            if line.endswith("\r\n"):
                trailing = "\r\n"
            elif line.endswith("\n"):
                trailing = "\n"
            updated = f"{key}={','.join(new_versions)}{trailing}"
            return list(env_lines[:idx]) + [updated] + list(env_lines[idx + 1:])
    raise KeyError(
        f"{key} not found in env file; add the plural key manually first "
        f"(M1 pre-populates it with the singular value)."
    )


def union_sorted(existing: Iterable[str], discovered: Iterable[str]) -> list[str]:
    return sorted(set(existing) | set(discovered), key=semver_key)


def version_underscored(version: str) -> str:
    """Return a version string with dots and dashes replaced by underscores.

    Used to build the toolchain-versions.env per-version SHA256 keys, e.g.
    "2.1.143" -> "2_1_143" -> CLAUDE_CODE_SHA256_2_1_143_WIN32_X64.
    """
    return version.replace(".", "_").replace("-", "_")
