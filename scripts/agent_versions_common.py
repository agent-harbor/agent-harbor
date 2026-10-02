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

import http.client
import json
import os
import re
import time
import urllib.error
import urllib.request
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Callable, Iterable, List, Optional, Sequence, Tuple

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
#   For claude-code the nix entries are indexed by platform only and refer to
#   the raw binaries served by downloads.claude.ai, not the compressed GitHub
#   release archives used by the Windows development environment.
#   For codex each entry additionally records the rust target triple.
TOOLS: List[dict] = [
    {
        "channel": "github-release",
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
        "unix_download_url_template": (
            "https://downloads.claude.ai/claude-code-releases/"
            "{version}/{target_key}/claude"
        ),
        "unix_checksum_manifest_url_template": (
            "https://downloads.claude.ai/claude-code-releases/{version}/manifest.json"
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
        "channel": "github-release",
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
    # ── Goose (block/goose) — GitHub release with per-platform target-triple
    # tarballs.  Unlike codex (whose unix_targets map to rust triples), the
    # "sources-asset" shape stores the literal upstream asset filename per
    # platform, so a nix `<slug>-sources` attrset carries {asset, sha256}.
    {
        "channel": "github-release",
        "sha_shape": "sources-asset",
        "env_key": "DIY_GOOSE_VERSIONS",
        "singular_env_key": "DIY_GOOSE_VERSION",
        "releases_url": "https://api.github.com/repos/block/goose/releases?per_page=100",
        "cache_filename": "goose-releases.json",
        "tool_slug": "goose",
        "env_sha_prefix": "GOOSE_SHA256",
        "nix_list_key": "goose",
        "nix_default_key": "goose-default",
        "nix_sha_key": "goose-sources",
        "download_url_template": (
            "https://github.com/block/goose/releases/download/v{version}/{asset}"
        ),
        # (env_key_suffix, literal asset filename)
        "windows_targets": [
            ("X86_64_PC_WINDOWS_MSVC", "goose-x86_64-pc-windows-msvc.zip"),
        ],
        # nix_platform -> literal upstream asset filename
        "unix_targets": {
            "darwin-arm64": "goose-aarch64-apple-darwin.tar.gz",
            "darwin-x64": "goose-x86_64-apple-darwin.tar.gz",
            "linux-arm64": "goose-aarch64-unknown-linux-gnu.tar.gz",
            "linux-x64": "goose-x86_64-unknown-linux-gnu.tar.gz",
        },
    },
    # ── OpenCode (anomalyco/opencode) — GitHub release.  SPECIAL: the linux-x64
    # asset is the AVX2-free "-baseline" variant so it runs on older CPUs (see
    # nix/package-sets/opencode-baseline.nix).  Asset names are stable across
    # the rolling window (verified v1.14.31 → v1.17.18).
    {
        "channel": "github-release",
        "sha_shape": "sources-asset",
        "env_key": "DIY_OPENCODE_VERSIONS",
        "singular_env_key": "DIY_OPENCODE_VERSION",
        "releases_url": "https://api.github.com/repos/anomalyco/opencode/releases?per_page=100",
        "cache_filename": "opencode-releases.json",
        "tool_slug": "opencode",
        "env_sha_prefix": "OPENCODE_SHA256",
        "nix_list_key": "opencode",
        "nix_default_key": "opencode-default",
        "nix_sha_key": "opencode-sources",
        "download_url_template": (
            "https://github.com/anomalyco/opencode/releases/download/v{version}/{asset}"
        ),
        "windows_targets": [
            ("WINDOWS_X64", "opencode-windows-x64.zip"),
            ("WINDOWS_ARM64", "opencode-windows-arm64.zip"),
        ],
        "unix_targets": {
            "darwin-arm64": "opencode-darwin-arm64.zip",
            "darwin-x64": "opencode-darwin-x64.zip",
            "linux-arm64": "opencode-linux-arm64.tar.gz",
            # AVX2-free baseline — required on the older-generation high-mem server.
            "linux-x64": "opencode-linux-x64-baseline.tar.gz",
        },
    },
    # ── npm-distributed agents.  These ship a single platform-independent
    # JS package; the "npm" channel discovers versions from the registry
    # (`time` map) and stores the upstream SRI integrity (sha512-…) verbatim,
    # which nix's fetchurl consumes directly as `hash`.  The tarball URL is
    # derived deterministically from the (scoped) package name.
    {
        "channel": "npm",
        "sha_shape": "npm-integrity",
        "env_key": "DIY_GEMINI_VERSIONS",
        "singular_env_key": "DIY_GEMINI_VERSION",
        "npm_package": "@google/gemini-cli",
        "npm_unscoped": "gemini-cli",
        "releases_url": "https://registry.npmjs.org/@google/gemini-cli",
        "cache_filename": "gemini-releases.json",
        "tool_slug": "gemini",
        "nix_list_key": "gemini",
        "nix_default_key": "gemini-default",
        "nix_sha_key": "gemini-npm",
    },
    {
        "channel": "npm",
        "sha_shape": "npm-integrity",
        "env_key": "DIY_QWEN_VERSIONS",
        "singular_env_key": "DIY_QWEN_VERSION",
        "npm_package": "@qwen-code/qwen-code",
        "npm_unscoped": "qwen-code",
        "releases_url": "https://registry.npmjs.org/@qwen-code/qwen-code",
        "cache_filename": "qwen-releases.json",
        "tool_slug": "qwen",
        "nix_list_key": "qwen",
        "nix_default_key": "qwen-default",
        "nix_sha_key": "qwen-npm",
    },
    # copilot (@github/copilot) is special: the top-level package is a tiny
    # `npm-loader.js` that execs a per-platform native binary shipped in a
    # separate optionalDependency package `@github/copilot-<platform>-<arch>`
    # (a ~140 MB self-contained executable + vendored ripgrep/prebuilds).  So
    # its version list comes from the main package, but each version's hash is
    # the per-platform native package's SRI integrity — the "npm-platform"
    # shape (nix `copilot-sources` = {ver:{plat:{package,integrity}}}).
    {
        "channel": "npm",
        "sha_shape": "npm-platform",
        "env_key": "DIY_COPILOT_VERSIONS",
        "singular_env_key": "DIY_COPILOT_VERSION",
        "npm_package": "@github/copilot",
        "npm_unscoped": "copilot",
        "releases_url": "https://registry.npmjs.org/@github/copilot",
        "cache_filename": "copilot-releases.json",
        "tool_slug": "copilot",
        "nix_list_key": "copilot",
        "nix_default_key": "copilot-default",
        "nix_sha_key": "copilot-sources",
        # nix_platform -> per-platform npm native package name.
        "npm_platform_packages": {
            "darwin-arm64": "@github/copilot-darwin-arm64",
            "darwin-x64": "@github/copilot-darwin-x64",
            "linux-arm64": "@github/copilot-linux-arm64",
            "linux-x64": "@github/copilot-linux-x64",
        },
    },
    # NOTE — amp (@sourcegraph/amp) IS tracked, but NOT via the generic TOOLS
    # loop above.  It is a continuous-deployment npm agent with THOUSANDS of
    # published builds (many per calendar day), each tagged 0.0.<epoch>-g<sha>.
    # Enumerating "every release in the 60-day window" would yield thousands of
    # functionally-identical builds — an unrunnable matrix.  It also cannot flow
    # through the generic loop because (a) EVERY amp version carries a `-g<sha>`
    # segment, which `normalize_npm_releases` classifies as a prerelease (so
    # `discover_recent_versions` would drop them all), and (b) its versions are
    # NOT semver-sortable (`semver_key` chokes on the epoch+sha tail).  amp is
    # therefore handled by the dedicated cadence-capped helpers below
    # (`amp_cadence_versions` / `discover_amp_versions` / `prune_amp_versions`),
    # mirroring the nix-only special-casing of cursor and grok.  See the
    # AMP_WINDOW_CADENCE constant for the "latest-per-day" policy.
    #
    # NOTE — agents intentionally NOT auto-enumerated at all (tracked as a
    # single "current" pin instead of a rolling window):
    #   * (none currently — cursor-cli and grok are handled below via their own
    #     nix-only discovery paths.)
    # See specs Multi-Version-Agent-Compatibility.
]


# ---------------------------------------------------------------------------
# Cursor CLI — a NON-GitHub, calendar-versioned agent.
#
# Cursor does not fit the ``TOOLS`` model above: it is distributed from
# downloads.cursor.com (no GitHub Releases API), its versions are lab build ids
# (a ``YYYY.MM.DD`` calendar date + a build suffix, e.g.
# ``2026.06.19-20-24-33-653a7fb``) rather than semver tags, it ships only for
# unix (linux/darwin × x64/arm64 — no Windows build), and its version list lives
# ONLY in ``nix/agent-versions.nix`` (never in the Windows toolchain env file).
#
# The public install page exposes ONLY the latest build, so — unlike the GitHub
# tools — we cannot enumerate historical releases. The daily CI run therefore
# accumulates the rolling window one build at a time and self-prunes entries
# whose calendar date falls outside the window.
CURSOR_INSTALL_URL = "https://cursor.com/install"
CURSOR_DOWNLOAD_URL_TEMPLATE = (
    "https://downloads.cursor.com/lab/{version}/{url_path}/agent-cli-package.tar.gz"
)
# Nix platform key -> download-URL os/arch path segment (linux-x64 -> linux/x64).
CURSOR_PLATFORMS = {
    "linux-x64": "linux/x64",
    "linux-arm64": "linux/arm64",
    "darwin-x64": "darwin/x64",
    "darwin-arm64": "darwin/arm64",
}
CURSOR_NIX_LIST_KEY = "cursor"
CURSOR_NIX_DEFAULT_KEY = "cursor-default"
CURSOR_NIX_SHA_KEY = "cursor-sha256"

# A cursor lab build id: YYYY.MM.DD followed by a build suffix (a commit hash or
# a hyphen-joined timestamp+hash, e.g. "-653a7fb" or "-20-24-33-653a7fb").
_CURSOR_VERSION_RE = re.compile(r"^(\d{4})\.(\d{2})\.(\d{2})-[0-9a-f-]+$")


def cursor_version_date(version: str) -> datetime | None:
    """Parse the YYYY.MM.DD calendar date embedded in a cursor lab build id."""
    match = _CURSOR_VERSION_RE.match(version.strip())
    if not match:
        return None
    year, month, day = (int(match.group(i)) for i in (1, 2, 3))
    try:
        return datetime(year, month, day, tzinfo=timezone.utc)
    except ValueError:
        return None


def cursor_version_key(version: str) -> Tuple[int, int, int, str]:
    """Sort cursor versions by calendar date, then by the raw build suffix."""
    parsed = cursor_version_date(version)
    if parsed is None:
        return (0, 0, 0, version)
    return (parsed.year, parsed.month, parsed.day, version)


def fetch_cursor_latest_version(timeout: int = 30) -> str | None:
    """Return cursor's latest lab build id from the public install page.

    The install script embeds the current build in a ``.../lab/<version>/...``
    download URL; extract the first such ``<version>``. Returns None if the page
    cannot be fetched or no lab build id is found.
    """
    req = urllib.request.Request(
        CURSOR_INSTALL_URL,
        headers={"User-Agent": "agent-harbor discover-agent-versions"},
    )
    with urllib.request.urlopen(req, timeout=timeout) as response:
        body = response.read().decode("utf-8", errors="replace")
    match = re.search(r"lab/(\d{4}\.\d{2}\.\d{2}-[0-9a-f-]+)/", body)
    return match.group(1) if match else None


def load_cached_cursor_latest(cache_dir: Path) -> str | None:
    """Offline mode: read the latest build id from ``<cache>/cursor-install.txt``."""
    path = cache_dir / "cursor-install.txt"
    if not path.exists():
        return None
    return path.read_text(encoding="utf-8").strip() or None


def discover_cursor_versions(
    latest: str | None,
    existing: Sequence[str],
) -> list[str]:
    """Union ``latest`` into ``existing`` (read-half: add-only, never prune).

    Mirrors the GitHub tools' :func:`union_sorted` semantics — the discover
    (read) half only proposes ADDING the newly-seen latest build; dropping
    builds that have aged out of the rolling window is the write half's job
    (see :func:`prune_cursor_versions`). Because cursor's install page exposes
    only the latest build, the list grows one build per CI run.
    """
    combined = set(existing)
    if latest:
        combined.add(latest)
    return sorted(combined, key=cursor_version_key)


def prune_cursor_versions(
    versions: Sequence[str],
    now: datetime,
    window_days: int = WINDOW_DAYS,
) -> list[str]:
    """Drop cursor builds whose calendar date is older than the rolling window.

    Used by the write half (update-agent-versions.py). A version whose date
    cannot be parsed is conservatively KEPT (never dropped on age we can't
    prove), symmetric to the GitHub tools' :func:`classify_release_versions`.
    """
    cutoff = now - timedelta(days=window_days)
    kept = [
        version
        for version in versions
        if (date := cursor_version_date(version)) is None or date >= cutoff
    ]
    return sorted(kept, key=cursor_version_key)


# ---------------------------------------------------------------------------
# Grok CLI (xAI) — a vendor-CDN agent with NO release feed AND no per-version
# publish dates.
#
# Grok ships from x.ai/cli (a Cloudflare-fronted CDN, with a GCS fallback):
#
#   * the "stable" channel pointer at ``https://x.ai/cli/stable`` is a plain
#     version string (e.g. ``0.2.103``);
#   * each build is a bare per-platform binary at
#     ``https://x.ai/cli/grok-<version>-<os>-<arch>`` (``.exe`` on windows),
#     where ``<os>`` is ``linux``/``macos``/``windows`` and ``<arch>`` is
#     ``x86_64``/``aarch64``.
#
# Unlike the GitHub/npm tools there is no API to enumerate history and — unlike
# even cursor — there are NO per-version publish dates, so the rolling 60-day
# window cannot be computed by date. xAI PURGES old MINORS (every ``0.1.x`` /
# ``0.0.x`` build 404s), while the CURRENT minor keeps a dense sequential run of
# patches (``0.2.0 .. 0.2.<latest>``). We therefore model grok's window as a
# FORWARD-CAPTURE slice of the current minor: probe ``grok-<minor>.<N>`` upward
# from the stable pointer to find the newest available patch, track the newest
# ``GROK_WINDOW_RECENT`` patches of that minor, and drop everything outside the
# current minor (it is unreachable anyway). CI adds new patches as they appear
# and the whole set self-resets when xAI rolls to a new minor.
GROK_STABLE_URL = "https://x.ai/cli/stable"
GROK_DOWNLOAD_URL_TEMPLATE = "https://x.ai/cli/grok-{version}-{platform}"
# Platform tokens are xAI's own ``<os>-<arch>`` download segments and double as
# the nix ``grok-sha256`` attribute keys (no dash->slash remap needed, unlike
# cursor). Windows is intentionally omitted: the nix matrix never builds it.
GROK_PLATFORMS = [
    "linux-x86_64",
    "linux-aarch64",
    "macos-x86_64",
    "macos-aarch64",
]
# The platform used for availability probing (any published platform works; the
# dense patch run is identical across platforms).
GROK_PROBE_PLATFORM = "linux-x86_64"
GROK_NIX_LIST_KEY = "grok"
GROK_NIX_DEFAULT_KEY = "grok-default"
GROK_NIX_SHA_KEY = "grok-sha256"
# How many of the newest current-minor patches to track. With no publish dates,
# and a current minor holding ~100 dense, functionally-identical patches, the
# window is a bounded recent slice rather than a date cut. Keeps per-version
# archive capture + build verification tractable (mirrors cursor's small list).
GROK_WINDOW_RECENT = 3

_GROK_VERSION_RE = re.compile(r"^(\d+)\.(\d+)\.(\d+)(?:-[A-Za-z0-9._]+)?$")


def grok_version_key(version: str) -> Tuple[int, int, int, str]:
    """Sort grok versions numerically by ``major.minor.patch`` (suffix last)."""
    match = _GROK_VERSION_RE.match(version.strip())
    if not match:
        return (0, 0, 0, version)
    major, minor, patch = (int(match.group(i)) for i in (1, 2, 3))
    return (major, minor, patch, version)


def grok_minor(version: str) -> str | None:
    """Return the ``major.minor`` prefix of a grok version, or None if unparsed."""
    match = _GROK_VERSION_RE.match(version.strip())
    if not match:
        return None
    return f"{match.group(1)}.{match.group(2)}"


def fetch_grok_stable_version(timeout: int = 30) -> str | None:
    """Return grok's stable channel pointer (a plain version string) or None."""
    req = urllib.request.Request(
        GROK_STABLE_URL,
        headers={"User-Agent": "agent-harbor discover-agent-versions"},
    )
    with urllib.request.urlopen(req, timeout=timeout) as response:
        body = response.read().decode("utf-8", errors="replace")
    version = body.strip().splitlines()[0].strip() if body.strip() else ""
    return version or None


def load_cached_grok_stable(cache_dir: Path) -> str | None:
    """Offline mode: read the stable pointer from ``<cache>/grok-stable.txt``."""
    path = cache_dir / "grok-stable.txt"
    if not path.exists():
        return None
    return path.read_text(encoding="utf-8").strip() or None


def load_cached_grok_available(cache_dir: Path) -> list[str] | None:
    """Offline mode: read the available current-minor patch list (one per line)
    from ``<cache>/grok-available.txt``. Returns None when the file is absent so
    callers can fall back to deriving the recent slice from the stable pointer."""
    path = cache_dir / "grok-available.txt"
    if not path.exists():
        return None
    return [line.strip() for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]


def grok_head_available(version: str, platform: str = GROK_PROBE_PLATFORM, timeout: int = 30) -> bool:
    """Return True if ``grok-<version>-<platform>`` exists on the CDN (HEAD 200)."""
    url = GROK_DOWNLOAD_URL_TEMPLATE.format(version=version, platform=platform)
    req = urllib.request.Request(
        url,
        method="HEAD",
        headers={"User-Agent": "agent-harbor discover-agent-versions"},
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as response:
            return 200 <= response.status < 400
    except urllib.error.HTTPError:
        return False
    except urllib.error.URLError:
        return False


def enumerate_grok_recent(
    stable: str,
    platform: str = GROK_PROBE_PLATFORM,
    recent: int = GROK_WINDOW_RECENT,
    probe=grok_head_available,
    timeout: int = 30,
) -> list[str]:
    """Return the newest ``recent`` available patches of the current minor.

    Probes ``grok-<minor>.<N>`` UPWARD from the stable pointer's patch number to
    find the newest published patch (the stable channel can lag a just-released
    patch, e.g. stable=0.2.103 while 0.2.104 already exists), then returns that
    patch and its immediate predecessors within the same minor. The current
    minor's patch run is dense (0.2.0..0.2.<latest>), so no downward probing is
    needed to fill the slice. Returns [] if the stable pointer is unparseable.
    """
    match = _GROK_VERSION_RE.match(stable.strip())
    if not match:
        return []
    minor = f"{match.group(1)}.{match.group(2)}"
    start = int(match.group(3))
    # Walk upward from the stable patch until the first 404 — dense sequential.
    newest = start
    probe_n = start
    while probe(f"{minor}.{probe_n + 1}", platform, timeout):
        probe_n += 1
        newest = probe_n
    low = max(0, newest - recent + 1)
    return [f"{minor}.{n}" for n in range(low, newest + 1)]


def discover_grok_versions(available: Sequence[str], existing: Sequence[str]) -> list[str]:
    """Union ``available`` into ``existing`` (read half: add-only, never prune).

    Mirrors :func:`discover_cursor_versions`: the discover (read) half only
    proposes ADDING newly-seen current-minor patches; dropping versions that
    aged out of the window (old minors) is the write half's job — see
    :func:`prune_grok_versions`.
    """
    combined = set(existing)
    combined.update(available)
    return sorted(combined, key=grok_version_key)


def prune_grok_versions(
    versions: Sequence[str],
    current_minor: str | None,
    recent: int = GROK_WINDOW_RECENT,
) -> list[str]:
    """Drop grok versions outside the current minor, then cap to newest ``recent``.

    Used by the write half (update-agent-versions.py). xAI purges old minors
    (they 404), so any tracked version whose minor differs from ``current_minor``
    is unbuildable and is dropped. With no per-version dates the remaining
    window is the newest ``recent`` patches of the live minor.
    """
    if current_minor is None:
        return sorted(set(versions), key=grok_version_key)[-recent:]
    in_minor = [v for v in versions if grok_minor(v) == current_minor]
    return sorted(set(in_minor), key=grok_version_key)[-recent:]


# ---------------------------------------------------------------------------
# Amp (Sourcegraph) — an npm continuous-deployment agent tracked with a
# CADENCE-CAPPED rolling window.
#
# Amp publishes to npm as ``@sourcegraph/amp`` (a thin wrapper that pulls the
# per-platform native binary from ``@ampcode/cli-<os>-<arch>`` — the same
# per-platform "npm-platform" shape copilot uses).  It deploys continuously:
# THOUSANDS of builds, many per calendar day, each tagged
# ``0.0.<epoch-seconds>-g<short-sha>``.  A literal "every release in 60 days"
# matrix would be thousands of functionally-identical builds — unrunnable.
#
# CADENCE POLICY (AMP_WINDOW_CADENCE = "latest-per-day"): within the trailing
# 60-day window, keep AT MOST ONE build per calendar day — the LATEST published
# that day (by the npm packument ``time`` map) — PLUS always the current
# ``dist-tags.latest``.  This bounds the matrix to ~60 versions while genuinely
# covering the window.  The discover (read) half is add-only and unions the
# capped set into the existing list (like cursor/grok forward-capture); the
# update (write) half re-derives the capped set and prunes anything that has
# aged out of the window.
#
# CAVEAT (mirrors grok's GROK_WINDOW_RECENT forward-capture caveat): the
# committed set in nix/agent-versions.nix may lag the full 60-day cadence set,
# because each tracked version needs a recorded ``agent-requests/amp/<ver>``
# archive (coverage gate) and a per-version nix build.  CI grows the committed
# set toward the full cadence set one day at a time as archives are captured.
AMP_NPM_PACKAGE = "@sourcegraph/amp"
AMP_REGISTRY_URL = "https://registry.npmjs.org/@sourcegraph/amp"
AMP_CACHE_FILENAME = "amp-releases.json"
AMP_NIX_LIST_KEY = "amp"
AMP_NIX_DEFAULT_KEY = "amp-default"
AMP_NIX_SHA_KEY = "amp-sources"

# AntiGravity CLI (`agy`): a nix-only agent whose window is maintained by hand
# (no release-feed discovery, so update-agent-versions.py has no apply arm for
# it). Its pins are still pins, and still have to sit inside its window — see
# channel_stale_pins in update-agent-versions.py.
AGY_NIX_LIST_KEY = "agy"
AGY_NIX_DEFAULT_KEY = "agy-default"
# The cadence-cap policy name (see the block comment above). Kept as a named
# constant so the discover/update scripts and docs reference one string.
AMP_WINDOW_CADENCE = "latest-per-day"
# nix platform key -> the per-platform native npm package carrying that
# platform's amp binary (SRI integrity stored verbatim in ``amp-sources``,
# consumed by nix fetchurl as ``hash`` — the "npm-platform" shape, like copilot).
AMP_NPM_PLATFORM_PACKAGES = {
    "darwin-arm64": "@ampcode/cli-darwin-arm64",
    "darwin-x64": "@ampcode/cli-darwin-x64",
    "linux-arm64": "@ampcode/cli-linux-arm64",
    "linux-x64": "@ampcode/cli-linux-x64",
}
# An amp RELEASE build: ``0.0.<epoch-seconds>-g<short-sha>``. The ``-dev`` and
# other odd suffixes are NOT release builds and are excluded from the cadence.
_AMP_RELEASE_RE = re.compile(r"^0\.0\.(\d+)-g[0-9a-f]+$")


def amp_version_key(version: str) -> Tuple[int, str]:
    """Sort amp versions by their embedded epoch seconds (then raw string).

    ``semver_key`` cannot be used: an amp version's third dotted component is
    ``<epoch>-g<sha>``, which is not an integer. The epoch is monotonic with
    publish time, so it is a stable chronological sort key.
    """
    match = _AMP_RELEASE_RE.match(version.strip())
    if not match:
        return (0, version)
    return (int(match.group(1)), version)


def amp_cadence_versions(
    doc: dict,
    now: datetime,
    window_days: int = WINDOW_DAYS,
) -> list[str]:
    """Return the cadence-capped in-window amp set (see AMP_WINDOW_CADENCE).

    Selects, from the npm packument ``doc``, the LATEST release build per
    calendar day within the trailing ``window_days`` window, plus the current
    ``dist-tags.latest``. Non-release builds (``-dev`` etc.) and versions with
    no/undeterminable publish time are ignored.
    """
    versions = doc.get("versions", {}) or {}
    times = doc.get("time", {}) or {}
    latest = (doc.get("dist-tags", {}) or {}).get("latest")
    cutoff = now - timedelta(days=window_days)
    by_day: dict[str, Tuple[str, datetime]] = {}
    for version in versions:
        if not _AMP_RELEASE_RE.match(version):
            continue
        stamp = times.get(version)
        if not stamp:
            continue
        try:
            published = parse_iso8601(stamp)
        except ValueError:
            continue
        if published < cutoff or published > now:
            continue
        day = published.date().isoformat()
        current = by_day.get(day)
        if current is None or published > current[1]:
            by_day[day] = (version, published)
    selected = {entry[0] for entry in by_day.values()}
    # dist-tags.latest is ALWAYS included (it is the day's newest build anyway,
    # but this also captures a latest published moments ago on the boundary).
    if latest and _AMP_RELEASE_RE.match(latest):
        selected.add(latest)
    return sorted(selected, key=amp_version_key)


def discover_amp_versions(capped: Sequence[str], existing: Sequence[str]) -> list[str]:
    """Union the cadence-capped set into ``existing`` (read half: add-only).

    Mirrors :func:`discover_grok_versions` / :func:`discover_cursor_versions`:
    the discover (read) half only proposes ADDING newly-seen cadence versions;
    dropping versions that aged out of the window is the write half's job (see
    :func:`prune_amp_versions`).
    """
    return sorted(set(existing) | set(capped), key=amp_version_key)


def prune_amp_versions(
    versions: Sequence[str],
    doc: dict,
    now: datetime,
    window_days: int = WINDOW_DAYS,
) -> list[str]:
    """Drop amp versions outside the cadence-capped window (write-half prune).

    The kept set is exactly the freshly-derived cadence set: a version stays iff
    it is the latest-per-day build within the window (or dist-tags.latest).
    """
    keep = set(amp_cadence_versions(doc, now, window_days))
    return sorted(keep, key=amp_version_key)


def load_amp_packument(cache_dir: Path | None) -> dict | None:
    """Load the amp npm packument (from ``<cache>/amp-releases.json`` or live).

    Returns None in cache mode when the snapshot is absent (so the other tools'
    hermetic tests, which never ship an amp fixture, treat amp as a no-op).
    """
    if cache_dir is not None:
        path = cache_dir / AMP_CACHE_FILENAME
        if not path.is_file():
            return None
        with path.open("r", encoding="utf-8") as handle:
            return json.load(handle)
    return fetch_npm_registry(AMP_REGISTRY_URL)


def parse_nix_string_list(nix_text: str, key: str) -> list[str]:
    """Extract the quoted items of a ``<key> = [ "a" "b" ];`` nix list.

    Best-effort textual parse — the agent-versions.nix version lists are simple
    literal string arrays. Returns [] if the key is absent.
    """
    match = re.search(
        rf'(?m)^\s*{re.escape(key)}\s*=\s*\[(.*?)\]\s*;', nix_text, re.DOTALL
    )
    if not match:
        return []
    return re.findall(r'"([^"]+)"', match.group(1))


def parse_nix_string_scalar(nix_text: str, key: str) -> str | None:
    """Extract the value of a ``<key> = "...";`` nix scalar (or None)."""
    match = re.search(rf'(?m)^\s*{re.escape(key)}\s*=\s*"([^"]*)"\s*;', nix_text)
    return match.group(1) if match else None


def rewrite_nix_string_list(
    nix_text: str, key: str, versions: Sequence[str], item_indent: str = "  "
) -> str:
    """Return ``nix_text`` with ``key``'s list body replaced by ``versions``.

    Preserves the list's leading indentation and renders one quoted item per
    line (matching the agent-versions.nix house style). Raises KeyError when the
    key is absent.
    """
    pattern = re.compile(
        rf'(?m)^(?P<lead>[ \t]*){re.escape(key)}\s*=\s*\[.*?\]\s*;', re.DOTALL
    )

    def repl(match: "re.Match[str]") -> str:
        lead = match.group("lead")
        items = "".join(f'{lead}{item_indent}"{v}"\n' for v in versions)
        return f"{lead}{key} = [\n{items}{lead}];"

    new_text, count = pattern.subn(repl, nix_text, count=1)
    if count == 0:
        raise KeyError(f"nix list {key} not found in agent-versions.nix")
    return new_text


def rewrite_nix_string_scalar(nix_text: str, key: str, value: str) -> str:
    """Return ``nix_text`` with the ``<key> = "...";`` scalar set to ``value``."""
    pattern = re.compile(rf'(?m)^([ \t]*){re.escape(key)}\s*=\s*"[^"]*"\s*;')
    new_text, count = pattern.subn(
        lambda m: f'{m.group(1)}{key} = "{value}";', nix_text, count=1
    )
    if count == 0:
        raise KeyError(f"nix scalar {key} not found in agent-versions.nix")
    return new_text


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


def github_headers() -> dict:
    """
    Request headers for the GitHub REST API.

    Honours ``GITHUB_TOKEN``/``GH_TOKEN`` when present.  Unauthenticated
    callers get 60 requests/hour and are the first to be shed when a repo with
    a very large release feed (openai/codex publishes ~150 assets per release)
    makes the API time out, so CI and local runs both want the token.
    """
    headers = {
        "Accept": "application/vnd.github+json",
        "User-Agent": "agent-harbor discover-agent-versions",
        "X-GitHub-Api-Version": "2022-11-28",
    }
    token = os.environ.get("GITHUB_TOKEN") or os.environ.get("GH_TOKEN")
    if token:
        headers["Authorization"] = f"Bearer {token}"
    return headers


# GitHub sheds load with 5xx on big release feeds, and 429/403 on secondary
# rate limits.  Both are transient, so retry with a linear backoff rather than
# failing a daily workflow (or a developer's one-shot run) on a blip.
RETRY_STATUSES = frozenset({403, 429, 500, 502, 503, 504})
RETRY_ATTEMPTS = 4
RETRY_BACKOFF_SECONDS = 3

# A response that dies PART WAY THROUGH THE BODY is not something the status
# check above can see: the headers arrived fine and the connection dropped
# afterwards, while ``json.load`` was still reading.  urllib surfaces that as
# ``http.client.IncompleteRead`` (Content-Length not satisfied) or as a reset /
# timeout on the socket, and NONE of those are ``URLError`` subclasses, so they
# used to escape the retry loop and fail the run outright.  openai/codex's
# release feed is ~29 MB and did exactly this twice in four local runs of the
# daily job; a plain re-run succeeded both times, which is the definition of
# the transient failure this loop exists to absorb.
RETRY_READ_ERRORS = (
    http.client.IncompleteRead,
    http.client.RemoteDisconnected,
    ConnectionResetError,
    TimeoutError,
)


def urlopen_json_with_retry(
    url: str,
    headers: dict,
    timeout: int = 30,
    attempts: int = RETRY_ATTEMPTS,
    sleep: Optional[Callable[[float], None]] = None,
):
    """
    GET ``url`` and decode the JSON body, retrying transient HTTP failures.

    ``sleep`` is injectable so tests can exercise the backoff without waiting.
    Non-retryable statuses (notably 404) propagate to the caller unchanged, as
    does a body that parses as invalid JSON — that is a real answer, not a blip.
    """
    pause = sleep if sleep is not None else time.sleep
    last: Exception | None = None
    for attempt in range(attempts):
        req = urllib.request.Request(url, headers=headers)
        try:
            with urllib.request.urlopen(req, timeout=timeout) as response:
                return json.load(response)
        except urllib.error.HTTPError as exc:
            if exc.code not in RETRY_STATUSES:
                raise
            last = exc
        except urllib.error.URLError as exc:
            last = exc
        except RETRY_READ_ERRORS as exc:
            # The body was truncated or the socket dropped mid-read; re-request.
            last = exc
        if attempt + 1 < attempts:
            pause(RETRY_BACKOFF_SECONDS * (attempt + 1))
    assert last is not None  # the loop only exits here after a failure
    raise last


def fetch_releases(url: str, timeout: int = 30) -> list[dict]:
    """Fetch the raw GitHub Releases payload for a repo."""
    return urlopen_json_with_retry(url, github_headers(), timeout)


def fetch_release_by_tag(
    releases_url: str, tag: str, timeout: int = 30
) -> Optional[dict]:
    """
    Fetch a single GitHub release by tag name.

    ``releases_url`` is the same ``.../releases?per_page=100`` URL the TOOLS
    table carries; the query string is dropped and ``/tags/<tag>`` appended,
    per https://docs.github.com/en/rest/releases/releases#get-a-release-by-tag-name.

    Used to reach releases that have fallen off the first page of the feed
    (the paged listing only returns the 100 most recent), so callers can read
    authoritative per-asset ``digest`` values without downloading artifacts.
    Returns ``None`` when the tag does not exist.
    """
    url = f"{releases_url.split('?', 1)[0]}/tags/{tag}"
    try:
        return urlopen_json_with_retry(url, github_headers(), timeout)
    except urllib.error.HTTPError as exc:
        if exc.code == 404:
            return None
        raise


def load_cached_releases(cache_dir: Path, filename: str):
    """Load a cached release snapshot from disk (a GitHub array or npm doc)."""
    path = cache_dir / filename
    with path.open("r", encoding="utf-8") as handle:
        return json.load(handle)


def fetch_npm_registry(url: str, timeout: int = 30) -> dict:
    """Fetch the npm registry packument (metadata document) for a package."""
    req = urllib.request.Request(
        url,
        headers={
            # The FULL packument is required: the abbreviated
            # ("application/vnd.npm.install-v1+json") document omits the
            # per-version ``time`` map that the rolling-window cut depends on.
            "Accept": "application/json",
            "User-Agent": "agent-harbor discover-agent-versions",
        },
    )
    with urllib.request.urlopen(req, timeout=timeout) as response:
        return json.load(response)


def normalize_npm_releases(doc: dict) -> list[dict]:
    """
    Convert an npm packument into the same shape ``discover_recent_versions``
    /``classify_release_versions`` consume for GitHub releases.

    Each published version becomes a pseudo-release dict:
        {"tag_name": <version>, "published_at": <time[version]>,
         "prerelease": <version has a '-' prerelease segment>, "draft": False}

    npm has no draft/prerelease flags, so a version is treated as a prerelease
    iff its semver carries a prerelease component (e.g. ``0.52.0-nightly.…``).
    The registry's ``time`` map holds ISO8601 publish timestamps; the special
    ``created``/``modified`` keys are ignored.
    """
    versions = doc.get("versions", {}) or {}
    times = doc.get("time", {}) or {}
    releases: list[dict] = []
    for version in versions:
        releases.append(
            {
                "tag_name": version,
                "published_at": times.get(version),
                "prerelease": "-" in version,
                "draft": False,
            }
        )
    return releases


def load_releases(tool: dict, cache_dir: Path | None) -> list[dict]:
    """
    Channel-aware release loader returning a normalized list of release dicts
    (GitHub shape) regardless of the tool's distribution channel.

    - github-release: the GitHub Releases API array (or its cached snapshot).
    - npm: the registry packument (or its cached snapshot), normalized via
      ``normalize_npm_releases``.
    """
    channel = tool.get("channel", "github-release")
    if cache_dir is not None:
        # Offline/test mode operates on whatever subset of fixtures is present;
        # a tool with no cached snapshot is simply treated as having no
        # releases (no discovery, no update) rather than erroring the whole run.
        if not (cache_dir / tool["cache_filename"]).is_file():
            return []
        raw = load_cached_releases(cache_dir, tool["cache_filename"])
    elif channel == "npm":
        raw = fetch_npm_registry(tool["releases_url"])
    else:
        raw = fetch_releases(tool["releases_url"])

    if channel == "npm":
        # Cached npm snapshots store the raw packument dict; live fetches too.
        return normalize_npm_releases(raw)
    return raw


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


def ensure_env_key(env_lines: Sequence[str], key: str) -> list[str]:
    """
    Return env_lines with a ``key=`` line appended if the key is absent.

    Used by the discovery diff for agents whose ``DIY_<AGENT>_VERSIONS`` line
    has not been seeded into the env file yet: appending an empty line lets
    ``update_env_lines`` fill it and the unified diff shows the addition.
    """
    prefix = f"{key}="
    for line in env_lines:
        stripped = line.lstrip()
        if stripped.startswith("#"):
            continue
        if stripped.rstrip("\r\n").strip().startswith(prefix):
            return list(env_lines)
    ending = _predominant_line_ending(env_lines)
    lines = list(env_lines)
    if lines and not lines[-1].endswith(("\n", "\r\n")):
        lines[-1] = lines[-1] + ending
    lines.append(f"{key}={ending}")
    return lines


def _predominant_line_ending(env_lines: Sequence[str]) -> str:
    for line in env_lines:
        if line.endswith("\r\n"):
            return "\r\n"
        if line.endswith("\n"):
            return "\n"
    return "\n"


def union_sorted(existing: Iterable[str], discovered: Iterable[str]) -> list[str]:
    return sorted(set(existing) | set(discovered), key=semver_key)


def version_underscored(version: str) -> str:
    """Return a version string with dots and dashes replaced by underscores.

    Used to build the toolchain-versions.env per-version SHA256 keys, e.g.
    "2.1.143" -> "2_1_143" -> CLAUDE_CODE_SHA256_2_1_143_WIN32_X64.
    """
    return version.replace(".", "_").replace("-", "_")
