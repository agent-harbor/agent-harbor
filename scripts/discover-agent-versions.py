#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
Discover new third-party agent releases and print a proposed
toolchain-versions.env update as a unified diff.

Rolling multi-version compatibility (see M1/M1x in
specs/Public/Multi-Version-Agent-Compatibility.milestones.org) requires
that every ``DIY_<AGENT>_VERSIONS`` list enumerate every release in the
rolling 60-day window.  This script does the discovery half: it queries
each tool's upstream release feed (GitHub Releases API for github-release
channels; the npm registry packument for npm channels — see
``TOOLS`` in ``agent_versions_common.py``), filters to versions published
within the rolling window, unions the result with the versions already
listed in the env file, and emits a unified diff to stdout.  A human or
scheduled CI job then applies the diff and adds the matching
``*_SHA256_*`` entries (github-release tools only) in the same PR.

The tools covered today are: claude-code, codex, goose, opencode
(github-release); gemini, qwen (npm, self-contained); copilot (npm,
per-platform native).

The script never mutates any file; the diff is advisory output only.
The M8/M8x write half lives in ``scripts/update-agent-versions.py``; the
shared discovery logic (fetching releases, filtering, parsing versions)
lives in ``scripts/agent_versions_common.py`` so the two scripts stay
in lock-step.

Offline / testing mode
----------------------
    --cache <dir>
        Read <dir>/<tool>-releases.json (one snapshot per entry in
        ``TOOLS``) instead of hitting the network.  Used by the
        regression tests in scripts/test_discover_agent_versions.py and
        scripts/test_discover_agent_channels.py, and by CI runs that
        want deterministic input.  Tools whose snapshot is absent are
        silently skipped (see ``load_releases``).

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
import os
import re
import sys
from datetime import datetime, timezone
from pathlib import Path
from typing import Sequence, Tuple

# Ensure ``scripts/`` is importable when this file is executed as a script.
# Python auto-adds sys.argv[0]'s directory to sys.path when invoked as
# ``python scripts/discover-agent-versions.py``, but ``python -m`` and some
# harnesses don't; add it explicitly for robustness.
_HERE = os.path.dirname(os.path.abspath(__file__))
if _HERE not in sys.path:
    sys.path.insert(0, _HERE)

# The shared helpers used by both the M1 read-half and the M8 write-half.
# The discover script's filename keeps its hyphenated shape for backwards
# compatibility; the import name is underscore so plain Python import works.
from agent_versions_common import (  # noqa: E402  # type: ignore[import-not-found]
    AMP_NIX_DEFAULT_KEY,
    AMP_NIX_LIST_KEY,
    CURSOR_NIX_DEFAULT_KEY,
    CURSOR_NIX_LIST_KEY,
    DEFAULT_ENV_FILE,
    DEFAULT_NIX_FILE,
    GROK_NIX_DEFAULT_KEY,
    GROK_NIX_LIST_KEY,
    REPO_ROOT,
    TOOLS,
    WINDOW_DAYS,
    amp_cadence_versions,
    amp_version_key,
    cursor_version_key,
    discover_amp_versions,
    discover_cursor_versions,
    discover_grok_versions,
    discover_recent_versions,
    enumerate_grok_recent,
    ensure_env_key,
    fetch_cursor_latest_version,
    fetch_grok_stable_version,
    grok_version_key,
    load_amp_packument,
    load_cached_cursor_latest,
    load_cached_grok_available,
    load_cached_grok_stable,
    load_releases,
    parse_iso8601,
    parse_nix_string_list,
    parse_versions_list,
    read_env_file,
    rewrite_nix_string_list,
    rewrite_nix_string_scalar,
    union_sorted,
    update_env_lines,
)


def build_diff(
    env_path: Path,
    env_lines: Sequence[str],
    updates: Sequence[Tuple[str, list[str]]],
) -> str:
    """Build a unified diff from the current env file to the proposed state."""
    proposed = list(env_lines)
    for key, versions in updates:
        proposed = ensure_env_key(proposed, key)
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


def cursor_diff(nix_path: Path, cache: Path | None) -> str:
    """Propose a cursor version-list update as a unified diff of agent-versions.nix.

    Cursor is the odd one out: it has no public release feed (vendor CDN /
    install script), is unix-only, and its version list lives ONLY in
    nix/agent-versions.nix (never the Windows env file). Its latest lab build id
    comes from the public install page — only the latest build is discoverable,
    so this is add-only (window pruning is the update script's job). Returns "" on
    no change.
    """
    nix_text = nix_path.read_text(encoding="utf-8")
    existing = parse_nix_string_list(nix_text, CURSOR_NIX_LIST_KEY)
    latest = (
        load_cached_cursor_latest(cache) if cache is not None else fetch_cursor_latest_version()
    )
    proposed = discover_cursor_versions(latest, existing)
    if proposed == existing:
        return ""

    updated = rewrite_nix_string_list(nix_text, CURSOR_NIX_LIST_KEY, proposed)
    if proposed:
        newest = sorted(proposed, key=cursor_version_key)[-1]
        updated = rewrite_nix_string_scalar(updated, CURSOR_NIX_DEFAULT_KEY, newest)

    try:
        rel = nix_path.relative_to(REPO_ROOT).as_posix()
    except ValueError:
        rel = str(nix_path)
    return "".join(
        difflib.unified_diff(
            nix_text.splitlines(keepends=True),
            updated.splitlines(keepends=True),
            fromfile=f"a/{rel}",
            tofile=f"b/{rel}",
        )
    )


def grok_diff(nix_path: Path, cache: Path | None) -> str:
    """Propose a grok version-list update as a unified diff of agent-versions.nix.

    Grok (xAI) has no release feed AND no per-version publish dates. Its version
    list lives ONLY in nix/agent-versions.nix. Discovery reads the stable channel
    pointer (x.ai/cli/stable) and probes ``grok-<minor>.<N>`` to enumerate the
    newest available current-minor patches (forward-capture window). This is
    add-only; dropping out-of-minor versions is the update script's job. Returns
    "" on no change.
    """
    nix_text = nix_path.read_text(encoding="utf-8")
    existing = parse_nix_string_list(nix_text, GROK_NIX_LIST_KEY)
    if cache is not None:
        stable = load_cached_grok_stable(cache)
        available = load_cached_grok_available(cache)
        if available is None and stable is not None:
            # No explicit snapshot: assume the stable pointer is the newest patch
            # and derive the recent slice from it (dense-sequential minor).
            available = enumerate_grok_recent(stable, probe=lambda *_a, **_k: False)
            if stable not in available:
                available = sorted({*available, stable}, key=grok_version_key)
    else:
        stable = fetch_grok_stable_version()
        available = enumerate_grok_recent(stable) if stable else []
    proposed = discover_grok_versions(available or [], existing)
    if proposed == existing:
        return ""

    updated = rewrite_nix_string_list(nix_text, GROK_NIX_LIST_KEY, proposed)
    if stable and stable in proposed:
        updated = rewrite_nix_string_scalar(updated, GROK_NIX_DEFAULT_KEY, stable)
    elif proposed:
        updated = rewrite_nix_string_scalar(
            updated, GROK_NIX_DEFAULT_KEY, sorted(proposed, key=grok_version_key)[-1]
        )

    try:
        rel = nix_path.relative_to(REPO_ROOT).as_posix()
    except ValueError:
        rel = str(nix_path)
    return "".join(
        difflib.unified_diff(
            nix_text.splitlines(keepends=True),
            updated.splitlines(keepends=True),
            fromfile=f"a/{rel}",
            tofile=f"b/{rel}",
        )
    )


def amp_diff(nix_path: Path, cache: Path | None, now: datetime, window_days: int) -> str:
    """Propose an amp version-list update as a unified diff of agent-versions.nix.

    Amp (Sourcegraph) is a continuous-deployment npm agent tracked with a
    cadence-capped window (latest-per-day + dist-tags.latest; see
    AMP_WINDOW_CADENCE). Its version list lives ONLY in nix/agent-versions.nix
    (amp is a nix-only agent with no Windows DIY sync). This is add-only: the
    discover half unions the cadence-capped set into the existing list; window
    pruning is the update script's job. Returns "" on no change (including when
    no packument is available in --cache mode — the other tools' hermetic tests
    ship no amp fixture and must see amp as a no-op).
    """
    doc = load_amp_packument(cache)
    if doc is None:
        return ""
    nix_text = nix_path.read_text(encoding="utf-8")
    # amp is nix-only; if the `amp` list key has not been seeded into
    # agent-versions.nix yet, there is nothing to rewrite (skip rather than
    # crash the whole discovery run for the other tools).
    if not re.search(rf"(?m)^\s*{re.escape(AMP_NIX_LIST_KEY)}\s*=\s*\[", nix_text):
        return ""
    existing = parse_nix_string_list(nix_text, AMP_NIX_LIST_KEY)
    capped = amp_cadence_versions(doc, now, window_days)
    proposed = discover_amp_versions(capped, existing)
    if proposed == existing:
        return ""

    updated = rewrite_nix_string_list(nix_text, AMP_NIX_LIST_KEY, proposed)
    latest = (doc.get("dist-tags", {}) or {}).get("latest")
    if latest and latest in proposed:
        updated = rewrite_nix_string_scalar(updated, AMP_NIX_DEFAULT_KEY, latest)
    elif proposed:
        updated = rewrite_nix_string_scalar(
            updated, AMP_NIX_DEFAULT_KEY, sorted(proposed, key=amp_version_key)[-1]
        )

    try:
        rel = nix_path.relative_to(REPO_ROOT).as_posix()
    except ValueError:
        rel = str(nix_path)
    return "".join(
        difflib.unified_diff(
            nix_text.splitlines(keepends=True),
            updated.splitlines(keepends=True),
            fromfile=f"a/{rel}",
            tofile=f"b/{rel}",
        )
    )


def parse_args(argv: Sequence[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description=(
            "Discover third-party agent releases across all tracked tools "
            "(claude-code, codex, goose, opencode, gemini, qwen, copilot, cursor) "
            "and propose an env-file update."
        ),
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument(
        "--env-file",
        type=Path,
        default=DEFAULT_ENV_FILE,
        help=f"Path to toolchain-versions.env (default: {DEFAULT_ENV_FILE}).",
    )
    parser.add_argument(
        "--nix-file",
        type=Path,
        default=DEFAULT_NIX_FILE,
        help=(
            f"Path to nix/agent-versions.nix (default: {DEFAULT_NIX_FILE}). Used for "
            "the cursor version list, which lives only in the Nix file (cursor is "
            "unix-only and has no Windows toolchain env entry)."
        ),
    )
    parser.add_argument(
        "--cache",
        type=Path,
        default=None,
        help=(
            "Read <cache>/<tool>-releases.json (one snapshot per tool) and "
            "<cache>/cursor-install.txt instead of the network. Missing snapshots "
            "are silently skipped."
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
    for tool in TOOLS:
        env_key = tool["env_key"]
        releases = load_releases(tool, args.cache)
        discovered = discover_recent_versions(releases, now, args.window_days)
        existing = parse_versions_list(env_lines, env_key)
        proposed = union_sorted(existing, discovered)
        if proposed != existing:
            updates.append((env_key, proposed))

    cursor_update = cursor_diff(args.nix_file, args.cache)
    grok_update = grok_diff(args.nix_file, args.cache)
    amp_update = amp_diff(args.nix_file, args.cache, now, args.window_days)

    if not updates and not cursor_update and not grok_update and not amp_update:
        print(
            "# No new agent releases in the last "
            f"{args.window_days} days; toolchain-versions.env and "
            "agent-versions.nix are already current."
        )
        return 0

    if updates:
        diff = build_diff(args.env_file, env_lines, updates)
        sys.stdout.write(diff)
        if not diff.endswith("\n"):
            sys.stdout.write("\n")
    if cursor_update:
        sys.stdout.write(cursor_update)
        if not cursor_update.endswith("\n"):
            sys.stdout.write("\n")
    if grok_update:
        sys.stdout.write(grok_update)
        if not grok_update.endswith("\n"):
            sys.stdout.write("\n")
    if amp_update:
        sys.stdout.write(amp_update)
        if not amp_update.endswith("\n"):
            sys.stdout.write("\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
