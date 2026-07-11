#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
Discover new claude-code and codex GitHub releases and print a proposed
toolchain-versions.env update as a unified diff.

Rolling multi-version compatibility (see M1 in
specs/Public/Multi-Version-Agent-Compatibility.milestones.org) requires
that DIY_CLAUDE_CODE_VERSIONS and DIY_CODEX_VERSIONS enumerate every
release from the last two months.  This script does the discovery half:
it queries the upstream Releases API (or a checked-in JSON snapshot),
filters to tags published within the rolling window, unions the result
with the versions already listed in the env file, and emits a unified
diff to stdout.  A human or scheduled CI job then applies the diff and
adds the matching *_SHA256_* entries in the same PR.

The script never mutates any file; the diff is advisory output only.

Offline / testing mode
----------------------
    --cache <dir>
        Read <dir>/claude-code-releases.json and <dir>/codex-releases.json
        instead of hitting the network.  Used by the regression test in
        scripts/test_discover_agent_versions.py and by CI runs that want
        deterministic input.

    --now <ISO8601>
        Pin the reference "now" for the rolling-window cut.  The tests
        depend on this to keep the fixture stable over time.

Usage
-----
    scripts/discover-agent-versions.py
        # Live GitHub query, default env file, system UTC "now".

    scripts/discover-agent-versions.py --cache tests/fixtures/github-releases
        # Offline (deterministic) query.

    scripts/discover-agent-versions.py --now 2026-07-11T00:00:00Z \\
        --cache tests/fixtures/github-releases \\
        --env-file /tmp/scratch-versions.env
        # Fully pinned invocation used by test_discover_agent_versions.py.
"""

from __future__ import annotations

import argparse
import difflib
import json
import re
import sys
import urllib.request
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Iterable, List, Sequence, Tuple

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_ENV_FILE = REPO_ROOT / "scripts" / "windows-devenv" / "toolchain-versions.env"

# "Last two months" on a rolling basis (see the milestone doc's rolling policy).
WINDOW_DAYS = 60

# Extract a `MAJOR.MINOR.PATCH` (or `.BUILD`) from a release tag.  The regex is
# deliberately permissive so it matches:
#   * `v2.1.143`            (claude-code)
#   * `2.1.143`             (bare)
#   * `rust-v0.131.0`       (codex monorepo tag)
#   * `codex-cli/v0.131.0`  (hypothetical scoped tag)
# It rejects prerelease suffixes like `v2.2.0-rc1` because the anchored `$`
# forces the tag to end at the semver core -- prereleases are additionally
# filtered by the `prerelease: true` flag upstream, but this belt-and-braces
# guard also catches non-flagged suffixes.
_TAG_VERSION_RE = re.compile(r"(?:^|[-/])v?(\d+\.\d+\.\d+(?:\.\d+)?)$")

# Tools we track.  Each entry is (env_key, releases_url, cache_filename).
TOOLS: List[Tuple[str, str, str]] = [
    (
        "DIY_CLAUDE_CODE_VERSIONS",
        "https://api.github.com/repos/anthropics/claude-code/releases?per_page=100",
        "claude-code-releases.json",
    ),
    (
        "DIY_CODEX_VERSIONS",
        "https://api.github.com/repos/openai/codex/releases?per_page=100",
        "codex-releases.json",
    ),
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
    return tuple(int(part) for part in version.split("."))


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


def update_env_lines(
    env_lines: Sequence[str],
    key: str,
    new_versions: Sequence[str],
) -> list[str]:
    """
    Return a new copy of env_lines with the value of `key` replaced by the
    comma-joined `new_versions`.  Raises KeyError if the key is missing --
    M1 pre-populates the plural key with the singular value, so a missing
    key is a schema bug the operator has to fix by hand.
    """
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


def build_diff(
    env_path: Path,
    env_lines: Sequence[str],
    updates: Sequence[Tuple[str, list[str]]],
) -> str:
    """Build a unified diff from the current env file to the proposed state."""
    proposed = list(env_lines)
    for key, versions in updates:
        proposed = update_env_lines(proposed, key, versions)

    try:
        rel = env_path.relative_to(REPO_ROOT).as_posix()
    except ValueError:
        rel = str(env_path)

    diff = difflib.unified_diff(
        env_lines,
        proposed,
        fromfile=f"a/{rel}",
        tofile=f"b/{rel}",
    )
    return "".join(diff)


def parse_args(argv: Sequence[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Discover claude-code / codex releases and propose an env-file update.",
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument(
        "--env-file",
        type=Path,
        default=DEFAULT_ENV_FILE,
        help=f"Path to toolchain-versions.env (default: {DEFAULT_ENV_FILE}).",
    )
    parser.add_argument(
        "--cache",
        type=Path,
        default=None,
        help=(
            "Read <cache>/claude-code-releases.json and <cache>/codex-releases.json "
            "instead of the network."
        ),
    )
    parser.add_argument(
        "--now",
        type=str,
        default=None,
        help="Pin the reference 'now' as an ISO8601 timestamp (default: system UTC).",
    )
    parser.add_argument(
        "--window-days",
        type=int,
        default=WINDOW_DAYS,
        help=f"Rolling support window in days (default: {WINDOW_DAYS}).",
    )
    return parser.parse_args(argv)


def main(argv: Sequence[str] | None = None) -> int:
    args = parse_args(argv if argv is not None else sys.argv[1:])

    if args.now:
        now = parse_iso8601(args.now)
    else:
        now = datetime.now(timezone.utc)

    env_lines = read_env_file(args.env_file)

    updates: list[Tuple[str, list[str]]] = []
    for env_key, url, cache_filename in TOOLS:
        if args.cache is not None:
            releases = load_cached_releases(args.cache, cache_filename)
        else:
            releases = fetch_releases(url)
        discovered = discover_recent_versions(releases, now, args.window_days)
        existing = parse_versions_list(env_lines, env_key)
        proposed = union_sorted(existing, discovered)
        if proposed != existing:
            updates.append((env_key, proposed))

    if not updates:
        print(
            "# No new claude-code or codex releases in the last "
            f"{args.window_days} days; toolchain-versions.env is already current."
        )
        return 0

    diff = build_diff(args.env_file, env_lines, updates)
    sys.stdout.write(diff)
    if not diff.endswith("\n"):
        sys.stdout.write("\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
