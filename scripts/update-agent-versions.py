#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
Rolling multi-version compatibility for claude-code and codex — WRITE half.

M8 in ``milestones/Multi-Version-Agent-Compatibility.milestones.org``
wires the daily "keep the version lists current" CI workflow.  This
script is the write half that companion workflow drives:

  * ``scripts/discover-agent-versions.py`` (M1) READS the upstream
    GitHub Releases feed and emits a proposed diff to stdout.
  * ``scripts/update-agent-versions.py``   (M8) APPLIES that diff —
    downloads / verifies per-target artifacts, computes SHA256s, edits
    ``scripts/windows-devenv/toolchain-versions.env`` and
    ``nix/agent-versions.nix``, and refuses to auto-bump the singular
    ``DIY_*_VERSION`` pins.

Behaviour summary
-----------------

For each supported tool (claude-code, codex):

  * Discover the rolling-window in-window and out-of-window version sets
    from the GitHub Releases API (or a ``--cache`` snapshot).
  * ADD any in-window version that is missing from the plural
    ``DIY_*_VERSIONS`` list: compute its per-target SHA256s (via the
    upstream checksum manifest when available, else by hashing the
    downloaded artifact), append the ``*_SHA256_<VER>_<TARGET>`` keys to
    the env file (grouped below the plural key, sorted by version), and
    extend the corresponding ``nix/agent-versions.nix`` list plus its
    per-version sha256 sub-attrset.
  * REMOVE any currently-listed version whose GitHub Releases API entry
    proves it is out-of-window: drop it from the plural list, its
    ``*_SHA256_<VER>_*`` keys, and its nix entries.  Silently keep any
    listed version whose publish date the discovery can't determine (an
    absent release page is not the same as a stale release).
  * The singular ``DIY_*_VERSION`` pin is NEVER auto-rolled.  If it
    falls outside the window, print a ``WARNING:`` line, leave every
    file untouched, and exit 3 so CI pages a human.  The same holds for
    the nix-only agents (amp, cursor, grok, agy), whose pins are checked
    against their ``nix/agent-versions.nix`` window by
    ``channel_stale_pins`` rather than by the TOOLS loop.

Exit codes
----------

  0 - Tree already reflects reality (idempotent no-op).
  2 - Diff produced; the workflow should open a PR.
  3 - Singular pin outside the window; a human must roll it forward.
  Other non-zero - hard error (network, malformed env file, etc.).

Options
-------

  --env-file <path>   Override the toolchain-versions.env path.
  --nix-file <path>   Override the nix/agent-versions.nix path.
  --cache <dir>       Offline mode.  Reads
                      ``<dir>/{claude-code,codex}-releases.json`` for
                      the release feed and ``<dir>/checksums.json`` for
                      per-target SHA256s.  Used by the hermetic tests.
  --now <ISO8601>     Pin the reference "now" for the rolling-window
                      cut.
  --dry-run           Print the planned edits to stdout; do not touch
                      any files.  Exit code semantics unchanged.
  --window-days <N>   Override the rolling window (default 60).
"""

from __future__ import annotations

import argparse
import difflib
import hashlib
import json
import os
import re
import sys
import time
import urllib.error
import urllib.request
from datetime import datetime, timezone
from pathlib import Path
from typing import Iterable, Optional, Sequence, Tuple

_HERE = os.path.dirname(os.path.abspath(__file__))
if _HERE not in sys.path:
    sys.path.insert(0, _HERE)

from agent_versions_common import (  # noqa: E402  # type: ignore[import-not-found]
    AGY_NIX_DEFAULT_KEY,
    AGY_NIX_LIST_KEY,
    AMP_NIX_DEFAULT_KEY,
    AMP_NIX_LIST_KEY,
    AMP_NIX_SHA_KEY,
    AMP_NPM_PLATFORM_PACKAGES,
    amp_cadence_versions,
    amp_version_key,
    discover_amp_versions,
    load_amp_packument,
    prune_amp_versions,
    CURSOR_DOWNLOAD_URL_TEMPLATE,
    CURSOR_NIX_DEFAULT_KEY,
    CURSOR_NIX_LIST_KEY,
    CURSOR_NIX_SHA_KEY,
    CURSOR_PLATFORMS,
    DEFAULT_ENV_FILE,
    DEFAULT_NIX_FILE,
    GROK_DOWNLOAD_URL_TEMPLATE,
    GROK_NIX_DEFAULT_KEY,
    GROK_NIX_LIST_KEY,
    GROK_NIX_SHA_KEY,
    GROK_PLATFORMS,
    REPO_ROOT,
    RETRY_BACKOFF_SECONDS,
    RETRY_STATUSES,
    TOOLS,
    WINDOW_DAYS,
    classify_release_versions,
    cursor_version_key,
    discover_cursor_versions,
    discover_grok_versions,
    enumerate_grok_recent,
    extract_version,
    fetch_cursor_latest_version,
    fetch_grok_stable_version,
    fetch_npm_registry,
    fetch_release_by_tag,
    fetch_releases,
    grok_minor,
    grok_version_key,
    load_cached_cursor_latest,
    load_cached_grok_available,
    load_cached_grok_stable,
    load_releases,
    parse_env_scalar,
    parse_iso8601,
    parse_nix_string_list,
    parse_nix_string_scalar,
    parse_versions_list,
    prune_cursor_versions,
    prune_grok_versions,
    read_env_file,
    rewrite_nix_string_list,
    rewrite_nix_string_scalar,
    semver_key,
    update_env_lines,
    version_underscored,
)


# ─────────────────────────────────────────────────────────────────────────
# Checksum acquisition
# ─────────────────────────────────────────────────────────────────────────

# Since 0.143.0, Codex spawns a sibling `codex-code-mode-host` executable to
# serve Code Mode, resolved next to the `codex` binary itself.  Without it the
# CLI prints "Code Mode is unavailable because failed to spawn code-mode host"
# and fails closed, so the Nix packaging has to install it alongside `codex`.
# Upstream ships it as a separate per-target release asset rather than inside
# the main `codex-<triple>.tar.gz`; see
# https://github.com/openai/codex/releases (asset `codex-code-mode-host-*`).
CODEX_CODE_MODE_HOST_ASSET_TEMPLATE = "codex-code-mode-host-{target}.tar.gz"

# Nix attribute (inside a `codex-sources.<version>.<platform>` block) and the
# ``--cache`` checksums.json target-key suffix used for that asset.  Both are
# optional: releases older than the feature simply omit them.
CODEX_CODE_MODE_HOST_NIX_KEY = "code-mode-host-sha256"
CODEX_CODE_MODE_HOST_CACHE_SUFFIX = "-code-mode-host"


class ChecksumSource:
    """
    Look up per-(tool, version, target) SHA256s.

    In ``--cache`` mode, reads a JSON manifest whose shape is::

        {
          "<tool_slug>": {
            "<version>": {
              "<target_key>": "<sha256>",
              ...
            }
          }
        }

    where ``<target_key>`` is either a windows env-suffix (``WIN32_X64``,
    ``X86_64_PC_WINDOWS_MSVC``, ...) or a unix nix platform slug
    (``linux-x64``, ``darwin-arm64``, ...).

    In live mode, downloads the exact artifact consumed by each platform and
    hashes it.  If upstream publishes a checksum manifest, we prefer that:
    it skips a full download while still recording the digest for the
    artifact the corresponding installer actually consumes.  This distinction
    matters for Claude Code: Windows consumes compressed GitHub release
    archives, while Nix consumes raw binaries from downloads.claude.ai.
    """

    def __init__(self, cache_dir: Path | None):
        self._cache_dir = cache_dir
        self._cached_manifest: dict | None = None
        # In-memory cache of parsed upstream SHASUMS manifests, keyed by URL.
        self._manifest_cache: dict[str, dict[str, str]] = {}
        # JSON platform manifests (for example Claude Code's raw binaries).
        self._platform_manifest_cache: dict[str, dict[str, str]] = {}
        # Per-tool live-mode caches for the newer channels.
        #   npm:          tool_slug -> {version: "sha512-<sri>"}
        #   github:       tool_slug -> {version: {asset_name: "<sha256hex>"}}
        #   npm-platform: (tool_slug, platform) -> {version: "sha512-<sri>"}
        self._npm_integrity_cache: dict[str, dict[str, str]] = {}
        self._github_digest_cache: dict[str, dict[str, dict[str, str]]] = {}
        self._npm_platform_cache: dict[tuple[str, str], dict[str, str]] = {}

    def _load_manifest_file(self) -> dict:
        if self._cache_dir is None:
            return {}
        if self._cached_manifest is not None:
            return self._cached_manifest
        path = self._cache_dir / "checksums.json"
        if not path.is_file():
            self._cached_manifest = {}
            return {}
        with path.open("r", encoding="utf-8") as handle:
            self._cached_manifest = json.load(handle)
        return self._cached_manifest

    def lookup_cached(
        self, tool_slug: str, version: str, target_key: str
    ) -> Optional[str]:
        manifest = self._load_manifest_file()
        try:
            return manifest[tool_slug][version][target_key]
        except KeyError:
            return None

    # ---- live-mode helpers ---------------------------------------------

    @staticmethod
    def _fetch_bytes(url: str, timeout: int = 60, attempts: int = 3) -> Optional[bytes]:
        """
        Download ``url``, or return ``None`` when it does not exist (404).

        Deliberately sends no credentials: this reaches vendor CDNs
        (downloads.claude.ai, downloads.cursor.com, x.ai) as well as GitHub,
        and a token must never be attached to a third-party host.  Transient
        failures are retried so a multi-hundred-megabyte run does not abort
        near the end.
        """
        last: Exception | None = None
        for attempt in range(attempts):
            req = urllib.request.Request(
                url,
                headers={
                    "User-Agent": "agent-harbor update-agent-versions",
                },
            )
            try:
                with urllib.request.urlopen(req, timeout=timeout) as response:
                    return response.read()
            except urllib.error.HTTPError as exc:
                if exc.code == 404:
                    return None
                if exc.code not in RETRY_STATUSES:
                    raise
                last = exc
            except urllib.error.URLError as exc:
                last = exc
            if attempt + 1 < attempts:
                time.sleep(RETRY_BACKOFF_SECONDS * (attempt + 1))
        assert last is not None  # only reachable after a failed attempt
        raise last

    def _fetch_manifest(self, manifest_url: str) -> dict[str, str]:
        """
        Fetch and parse a ``SHASUMS256.txt``-style manifest.  Returns a
        dict keyed by asset filename → lowercase sha256 hex.  Missing
        manifest is represented as an empty dict (cached to avoid re-fetching).
        """
        if manifest_url in self._manifest_cache:
            return self._manifest_cache[manifest_url]
        body = self._fetch_bytes(manifest_url)
        parsed: dict[str, str] = {}
        if body is not None:
            for raw in body.decode("utf-8", errors="replace").splitlines():
                # Standard `sha256sum` line: "<hex>  <filename>" (two spaces)
                # or "<hex> *<filename>" (asterisk = binary mode).
                stripped = raw.strip()
                if not stripped or stripped.startswith("#"):
                    continue
                parts = stripped.split(None, 1)
                if len(parts) != 2:
                    continue
                digest, filename = parts
                if filename.startswith("*"):
                    filename = filename[1:]
                parsed[filename.strip()] = digest.strip().lower()
        self._manifest_cache[manifest_url] = parsed
        return parsed

    def _fetch_platform_manifest(self, manifest_url: str) -> dict[str, str]:
        """
        Fetch a JSON manifest shaped as ``{"platforms": {name: metadata}}``.

        Each platform metadata object must expose a 64-character hexadecimal
        ``checksum``.  A missing manifest returns an empty mapping so callers
        can hash the exact artifact as a fallback; malformed manifests fail
        closed instead of silently recording an unrelated checksum.
        """
        if manifest_url in self._platform_manifest_cache:
            return self._platform_manifest_cache[manifest_url]

        body = self._fetch_bytes(manifest_url)
        if body is None:
            self._platform_manifest_cache[manifest_url] = {}
            return {}

        try:
            document = json.loads(body.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            raise RuntimeError(
                f"invalid JSON checksum manifest: {manifest_url}"
            ) from exc

        platforms = document.get("platforms") if isinstance(document, dict) else None
        if not isinstance(platforms, dict):
            raise RuntimeError(
                f"checksum manifest has no platforms object: {manifest_url}"
            )

        parsed: dict[str, str] = {}
        for platform, metadata in platforms.items():
            checksum = metadata.get("checksum") if isinstance(metadata, dict) else None
            if not isinstance(checksum, str) or re.fullmatch(
                r"[0-9a-fA-F]{64}", checksum
            ) is None:
                raise RuntimeError(
                    f"invalid checksum for platform {platform!r} in {manifest_url}"
                )
            parsed[str(platform)] = checksum.lower()

        self._platform_manifest_cache[manifest_url] = parsed
        return parsed

    def fetch_live(
        self,
        tool: dict,
        version: str,
        target_key: str,
    ) -> str:
        """
        Live-mode fetch: download the asset (or its checksum manifest) and
        return the sha256.  Only ever called when ``--cache`` is not set.
        """
        unix_targets = tool.get("unix_targets", {})
        unix_url_template = tool.get("unix_download_url_template")
        if target_key in unix_targets and unix_url_template is not None:
            manifest_template = tool.get("unix_checksum_manifest_url_template")
            if manifest_template is not None:
                manifest_url = manifest_template.format(version=version)
                checksum = self._fetch_platform_manifest(manifest_url).get(target_key)
                if checksum is not None:
                    return checksum

            artifact_url = unix_url_template.format(
                version=version,
                target_key=target_key,
            )
            body = self._fetch_bytes(artifact_url)
            if body is None:
                raise RuntimeError(
                    f"artifact not found: {artifact_url} "
                    f"(tool={tool['tool_slug']}, version={version}, "
                    f"target={target_key})"
                )
            return hashlib.sha256(body).hexdigest()

        asset_filename = _asset_filename(tool, target_key)
        if asset_filename is None:
            raise RuntimeError(
                f"internal error: no asset filename for {tool['tool_slug']} "
                f"{version} target {target_key!r}"
            )

        # Try the upstream SHASUMS256.txt manifest first (both claude-code and
        # codex publish one alongside the release assets when they can).
        release_base = tool["download_url_template"].split("{asset}")[0].format(
            version=version
        )
        # download_url_template is "…/download/{tag_variant}/{asset}"; the
        # substring before {asset} already ends with "/", so release_base is
        # ".../download/<tag>/".
        for manifest_name in ("SHASUMS256.txt", "SHA256SUMS", "checksums.txt"):
            manifest_url = release_base + manifest_name
            manifest = self._fetch_manifest(manifest_url)
            if asset_filename in manifest:
                return manifest[asset_filename]

        # Next, GitHub's own per-asset `digest` field (populated for releases
        # published since 2025). It is the sha256 of the very asset we are
        # about to fetch, so trusting it saves a full download — codex's
        # per-target tarballs are ~100 MB each.
        digest = self._release_asset_digests(tool, version).get(asset_filename)
        if digest is not None:
            return digest

        # Fall back: download the asset itself and hash it.  This is the
        # slow path but it always works.
        asset_url = tool["download_url_template"].format(
            version=version, asset=asset_filename
        )
        body = self._fetch_bytes(asset_url)
        if body is None:
            raise RuntimeError(
                f"asset not found: {asset_url} (tool={tool['tool_slug']}, "
                f"version={version}, target={target_key})"
            )
        return hashlib.sha256(body).hexdigest()

    # ---- newer channels: npm integrity + github asset digest ------------

    def _npm_integrity(self, tool: dict, version: str) -> str:
        slug = tool["tool_slug"]
        table = self._npm_integrity_cache.get(slug)
        if table is None:
            doc = fetch_npm_registry(tool["releases_url"])
            versions = doc.get("versions", {}) or {}
            table = {
                v: meta["dist"]["integrity"]
                for v, meta in versions.items()
                if isinstance(meta, dict) and "dist" in meta and "integrity" in meta["dist"]
            }
            self._npm_integrity_cache[slug] = table
        integrity = table.get(version)
        if integrity is None:
            raise RuntimeError(
                f"npm: no integrity for {slug}@{version} in registry packument"
            )
        return integrity

    def _github_digest_map(self, tool: dict) -> dict[str, dict[str, str]]:
        slug = tool["tool_slug"]
        table = self._github_digest_cache.get(slug)
        if table is None:
            table = {}
            for release in fetch_releases(tool["releases_url"]):
                version = extract_version(release.get("tag_name") or "")
                if not version:
                    continue
                assets: dict[str, str] = {}
                for asset in release.get("assets", []) or []:
                    digest = asset.get("digest") or ""
                    if digest.startswith("sha256:"):
                        assets[asset["name"]] = digest.split(":", 1)[1].lower()
                table[version] = assets
            self._github_digest_cache[slug] = table
        return table

    def _npm_platform_integrity(self, tool: dict, version: str, target_key: str) -> str:
        # target_key is the nix platform slug; map it to the per-platform npm
        # native package and read that package's SRI integrity for `version`.
        pkg = tool["npm_platform_packages"][target_key]
        key = (tool["tool_slug"], target_key)
        table = self._npm_platform_cache.get(key)
        if table is None:
            doc = fetch_npm_registry(f"https://registry.npmjs.org/{pkg}")
            versions = doc.get("versions", {}) or {}
            table = {
                v: meta["dist"]["integrity"]
                for v, meta in versions.items()
                if isinstance(meta, dict) and "dist" in meta and "integrity" in meta["dist"]
            }
            self._npm_platform_cache[key] = table
        integrity = table.get(version)
        if integrity is None:
            raise RuntimeError(
                f"npm-platform: no integrity for {pkg}@{version}"
            )
        return integrity

    def _github_asset_sha(self, tool: dict, version: str, target_key: str) -> str:
        # For the "sources-asset" shape, unix_targets maps platform -> the
        # literal upstream asset filename.  Windows env-suffixes (e.g.
        # WIN32_X64, X86_64_PC_WINDOWS_MSVC) resolve through windows_targets,
        # whose second tuple element is likewise the literal asset filename.
        asset = None
        for env_suffix, asset_name in tool.get("windows_targets", []) or []:
            if env_suffix == target_key:
                asset = asset_name
                break
        if asset is None:
            asset = tool["unix_targets"][target_key]
        by_version = self._github_digest_map(tool).get(version, {})
        if asset in by_version:
            return by_version[asset]
        # Fallback: the release predates GitHub's per-asset digest field — pull
        # the artifact and hash it.
        url = tool["download_url_template"].format(version=version, asset=asset)
        body = self._fetch_bytes(url)
        if body is None:
            raise RuntimeError(
                f"asset not found: {url} (tool={tool['tool_slug']}, "
                f"version={version}, target={target_key})"
            )
        return hashlib.sha256(body).hexdigest()

    def sha256(
        self,
        tool: dict,
        version: str,
        target_key: str,
    ) -> str:
        if self._cache_dir is not None:
            value = self.lookup_cached(tool["tool_slug"], version, target_key)
            if value is None:
                raise RuntimeError(
                    "cache mode: no sha256 for "
                    f"{tool['tool_slug']}/{version}/{target_key} in "
                    f"{self._cache_dir}/checksums.json"
                )
            return value
        shape = tool.get("sha_shape")
        if shape == "npm-integrity":
            return self._npm_integrity(tool, version)
        if shape == "npm-platform":
            return self._npm_platform_integrity(tool, version, target_key)
        if shape == "sources-asset":
            return self._github_asset_sha(tool, version, target_key)
        return self.fetch_live(tool, version, target_key)

    # ---- optional companion assets --------------------------------------

    def _release_asset_digests(self, tool: dict, version: str) -> dict[str, str]:
        """
        Best-effort ``{asset_name: sha256hex}`` for one release.

        Prefers the already-cached paged feed (one request for every version);
        falls back to a per-tag lookup for versions that have scrolled off it.
        An empty mapping means "we could not enumerate this release's assets",
        which callers must distinguish from "the asset is absent".
        """
        by_version = self._github_digest_map(tool).get(version)
        if by_version:
            return by_version

        # download_url_template is ".../download/{tag}/{asset}", so the segment
        # before {asset} yields the release tag for this version.
        release_base = tool["download_url_template"].split("{asset}")[0].format(
            version=version
        )
        tag = release_base.rstrip("/").rsplit("/", 1)[-1]
        release = fetch_release_by_tag(tool["releases_url"], tag)
        digests: dict[str, str] = {}
        if release is not None:
            for asset in release.get("assets", []) or []:
                digest = asset.get("digest") or ""
                if digest.startswith("sha256:"):
                    digests[asset["name"]] = digest.split(":", 1)[1].lower()
        # Memoise so a second platform on the same version costs no request.
        self._github_digest_cache.setdefault(tool["tool_slug"], {})[version] = digests
        return digests

    def optional_asset_sha256(
        self,
        tool: dict,
        version: str,
        target_key: str,
        asset: str,
    ) -> Optional[str]:
        """
        SHA256 of a release asset that only *some* versions publish.

        Returns ``None`` when the release predates the asset, so the caller can
        omit the corresponding Nix attribute instead of failing the run.
        ``target_key`` is the checksums.json key used in ``--cache`` mode.
        """
        if self._cache_dir is not None:
            return self.lookup_cached(tool["tool_slug"], version, target_key)

        digests = self._release_asset_digests(tool, version)
        if digests:
            # Authoritative asset list: absence here means the release really
            # does not publish it, so do not waste a download proving it.
            return digests.get(asset)

        url = tool["download_url_template"].format(version=version, asset=asset)
        body = self._fetch_bytes(url)
        if body is None:
            return None
        return hashlib.sha256(body).hexdigest()

    def codex_code_mode_host_sha256(
        self,
        tool: dict,
        version: str,
        platform: str,
        target: str,
    ) -> Optional[str]:
        """SHA256 of `codex-code-mode-host-<target>.tar.gz`, or None if absent."""
        return self.optional_asset_sha256(
            tool,
            version,
            f"{platform}{CODEX_CODE_MODE_HOST_CACHE_SUFFIX}",
            CODEX_CODE_MODE_HOST_ASSET_TEMPLATE.format(target=target),
        )


def _asset_filename(tool: dict, target_key: str) -> Optional[str]:
    """Return the upstream asset filename for a windows-target lookup."""
    tool_slug = tool["tool_slug"]
    for env_suffix, asset_infix in tool["windows_targets"]:
        if env_suffix == target_key:
            if tool_slug == "claude-code":
                return f"claude-{asset_infix}.zip"
            if tool_slug == "codex":
                return f"codex-{asset_infix}.exe.zip"
    # Unix targets — nix consumes upstream Linux/macOS assets.  Both tools
    # publish per-triple archives; the codex asset name is target-triple
    # based, claude-code uses a platform slug.
    if tool_slug == "claude-code":
        # e.g. claude-darwin-arm64.tar.gz
        return f"claude-{target_key}.tar.gz"
    if tool_slug == "codex":
        unix_targets = tool["unix_targets"]
        target_triple = unix_targets.get(target_key)
        if target_triple is None:
            return None
        return f"codex-{target_triple}.tar.gz"
    return None


# ─────────────────────────────────────────────────────────────────────────
# Env-file edit: SHA256 block management
# ─────────────────────────────────────────────────────────────────────────

def _sha_key(tool: dict, version: str, target_suffix: str) -> str:
    return f"{tool['env_sha_prefix']}_{version_underscored(version)}_{target_suffix}"


def _find_plural_line_idx(env_lines: Sequence[str], key: str) -> int:
    prefix = f"{key}="
    for idx, line in enumerate(env_lines):
        stripped = line.rstrip("\r\n").lstrip()
        if stripped.startswith(prefix):
            return idx
    raise KeyError(
        f"{key} not found in env file; add the plural key manually first "
        f"(M1 pre-populates it with the singular value)."
    )


def _find_sha_block_bounds(
    env_lines: Sequence[str],
    tool: dict,
) -> tuple[int, int]:
    """
    Return (start_idx, end_idx) — the half-open interval of consecutive
    per-version SHA256 lines that follow the plural key line.  If no per-
    version SHA256 line exists yet, both indices point at the first line
    AFTER the plural key.
    """
    plural_key = tool["env_key"]
    plural_idx = _find_plural_line_idx(env_lines, plural_key)
    # Per-version SHA lines start with e.g. "CLAUDE_CODE_SHA256_2_" or
    # "CODEX_SHA256_0_" — always prefix + underscore + digit.  We stop the
    # block at the first line that is not such a line (blank / comment /
    # other key), so intervening blank lines terminate the block.
    per_ver_re = re.compile(
        rf"^{re.escape(tool['env_sha_prefix'])}_\d"
    )
    start = plural_idx + 1
    end = start
    while end < len(env_lines):
        stripped = env_lines[end].rstrip("\r\n")
        if per_ver_re.match(stripped):
            end += 1
            continue
        break
    return start, end


def _line_ending(env_lines: Sequence[str]) -> str:
    for line in env_lines:
        if line.endswith("\r\n"):
            return "\r\n"
        if line.endswith("\n"):
            return "\n"
    return "\n"


def _rebuild_sha_block(
    tool: dict,
    versions: Sequence[str],
    known_shas: dict[tuple[str, str], str],
    line_ending: str,
) -> list[str]:
    """
    Return the per-version SHA256 lines for `versions`, sorted by version
    then by target order.  `known_shas` maps (version, target_suffix) →
    sha256 hex.  Any (version, target) missing from `known_shas` raises.
    """
    out: list[str] = []
    for version in sorted(versions, key=semver_key):
        for env_suffix, _asset_infix in tool["windows_targets"]:
            key = _sha_key(tool, version, env_suffix)
            sha = known_shas.get((version, env_suffix))
            if sha is None:
                raise RuntimeError(
                    f"missing sha256 for {tool['tool_slug']} {version} target "
                    f"{env_suffix}; refusing to write a partial env file"
                )
            out.append(f"{key}={sha}{line_ending}")
    return out


def _collect_existing_shas(
    env_lines: Sequence[str],
    tool: dict,
) -> dict[tuple[str, str], str]:
    """
    Scan the env file for existing per-version SHA256 entries for this
    tool.  Returns { (version_dots, target_suffix): sha256 }.
    """
    result: dict[tuple[str, str], str] = {}
    suffixes = [suffix for suffix, _ in tool["windows_targets"]]
    # Match: <PREFIX>_<VER_UNDERSCORED>_<TARGET_SUFFIX>=<HEX>
    prefix = tool["env_sha_prefix"]
    pattern = re.compile(
        rf"^{re.escape(prefix)}_(\d[\d_]*)_(" + "|".join(re.escape(s) for s in suffixes) + r")=([0-9a-fA-F]+)\s*$"
    )
    for line in env_lines:
        stripped = line.rstrip("\r\n")
        match = pattern.match(stripped)
        if match:
            ver_underscored, suffix, sha = match.groups()
            version = ver_underscored.replace("_", ".")
            result[(version, suffix)] = sha.lower()
    return result


def apply_env_updates(
    env_lines: list[str],
    tool: dict,
    new_versions: Sequence[str],
    additions: Sequence[str],
    removals: Sequence[str],
    sha_source: ChecksumSource,
) -> list[str]:
    """
    Rewrite the plural-key line and the SHA256 block below it for `tool`
    inside `env_lines`.  Returns a new list.
    """
    plural_key = tool["env_key"]
    # Windows DIY env-file management (M2) is only wired for tools whose plural
    # key already exists in the file (claude-code, codex). For agents added on
    # the Nix side only (the new github/npm channels), skip the env file
    # entirely and let apply_nix_updates carry the change.
    if not any(
        line.rstrip("\r\n").lstrip().startswith(f"{plural_key}=")
        for line in env_lines
    ):
        return env_lines
    # npm agents track no per-target Windows SHA keys.
    if not tool.get("windows_targets"):
        return update_env_lines(env_lines, plural_key, new_versions)
    # Update plural list.
    env_lines = update_env_lines(env_lines, plural_key, new_versions)

    # Gather existing SHAs, drop removed versions, and fetch any (version,
    # target) hashes that are missing.  We iterate every kept version rather
    # than only `additions` so a first-time bootstrap of a newly-tracked
    # agent (empty plural key, no existing SHA block) fills in every entry.
    existing = _collect_existing_shas(env_lines, tool)
    for removed in removals:
        for env_suffix, _ in tool["windows_targets"]:
            existing.pop((removed, env_suffix), None)
    for version in new_versions:
        for env_suffix, _ in tool["windows_targets"]:
            key = (version, env_suffix)
            if key not in existing:
                existing[key] = sha_source.sha256(tool, version, env_suffix)

    start, end = _find_sha_block_bounds(env_lines, tool)
    line_ending = _line_ending(env_lines) or "\n"
    new_block = _rebuild_sha_block(tool, new_versions, existing, line_ending)
    return env_lines[:start] + new_block + env_lines[end:]


# ─────────────────────────────────────────────────────────────────────────
# nix/agent-versions.nix edits
# ─────────────────────────────────────────────────────────────────────────

# Nix list literal like:
#   claude-code = [
#     "2.1.180"
#     "2.1.181"
#   ];
# The indent group is [ \t]* (NOT \s*) so it can't gobble the preceding
# newline — otherwise the whole rewrite gets shifted up a line and diffs
# grow blank-line noise.
_NIX_LIST_RE_TMPL = (
    r'^(?P<indent>[ \t]*){key}\s*=\s*\[(?P<body>.*?)\]\s*;'
)


def _find_nix_list(nix_text: str, key: str) -> tuple[int, int, str]:
    """Return (start_offset, end_offset, indent) for the whole list decl."""
    pattern = re.compile(
        _NIX_LIST_RE_TMPL.format(key=re.escape(key)),
        re.MULTILINE | re.DOTALL,
    )
    match = pattern.search(nix_text)
    if not match:
        raise RuntimeError(f"nix list attribute {key!r} not found in agent-versions.nix")
    return match.start(), match.end(), match.group("indent")


def _replace_nix_list(nix_text: str, key: str, versions: Sequence[str]) -> str:
    start, end, indent = _find_nix_list(nix_text, key)
    inner_indent = indent + "  "
    body_lines = [f'{inner_indent}"{v}"' for v in sorted(versions, key=semver_key)]
    replacement = (
        f"{indent}{key} = [\n"
        + "\n".join(body_lines)
        + f"\n{indent}];"
    )
    return nix_text[:start] + replacement + nix_text[end:]


def _replace_nix_scalar(nix_text: str, key: str, value: str) -> str:
    """Replace a `key = "value";` scalar in-place if present."""
    pattern = re.compile(
        rf'^(?P<indent>[ \t]*){re.escape(key)}\s*=\s*"[^"]*"\s*;',
        re.MULTILINE,
    )
    match = pattern.search(nix_text)
    if not match:
        # Absent scalar: leave unchanged.  M8's spec says never bump the
        # singular pin — if it's already absent we do nothing.
        return nix_text
    indent = match.group("indent")
    replacement = f'{indent}{key} = "{value}";'
    return nix_text[:match.start()] + replacement + nix_text[match.end():]


def _find_nix_attrset(nix_text: str, key: str) -> tuple[int, int, str]:
    """
    Return (start_offset, end_offset, indent) for a Nix attrset declaration
    like `claude-code-sha256 = { ... };` (potentially deeply nested).  We
    hand-parse braces to find the matching close so nested sub-attrsets
    don't confuse a naive regex.
    """
    header_re = re.compile(
        rf'^(?P<indent>[ \t]*){re.escape(key)}\s*=\s*\{{',
        re.MULTILINE,
    )
    match = header_re.search(nix_text)
    if not match:
        raise RuntimeError(f"nix attrset {key!r} not found in agent-versions.nix")
    start = match.start()
    indent = match.group("indent")
    # Walk from the opening brace.
    depth = 0
    i = match.end() - 1  # position of the opening '{'
    while i < len(nix_text):
        ch = nix_text[i]
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth == 0:
                # Look for the trailing ';' (possibly after whitespace).
                j = i + 1
                while j < len(nix_text) and nix_text[j] in " \t":
                    j += 1
                if j < len(nix_text) and nix_text[j] == ";":
                    return start, j + 1, indent
                return start, i + 1, indent
        i += 1
    raise RuntimeError(f"unclosed nix attrset {key!r}")


# The `<version> = { "<platform>" = "<sha256>"; }` attrset shape is shared by
# claude-code, cursor and grok — but NOT their platform vocabularies: grok is
# keyed by xAI's own download tokens (linux-x86_64, macos-aarch64, ...), not the
# nix platform slugs.  Callers therefore pass both the attribute name and the
# platform order; hardcoding claude-code's used to rewrite `grok-sha256` into a
# second `claude-code-sha256` block (and raise "missing sha256 ... platform
# darwin-arm64" before it got that far).
CLAUDE_SHA_PLATFORMS = ("darwin-arm64", "darwin-x64", "linux-arm64", "linux-x64")


def _render_platform_sha_entry(
    indent: str,
    version: str,
    shas: dict[str, str],
    platforms: Sequence[str],
    nix_key: str,
) -> str:
    """Render one `"<version>" = { "<platform>" = "<sha>"; ... };` block."""
    child_indent = indent + "  "
    lines = [f'{indent}"{version}" = {{']
    for platform in platforms:
        sha = shas.get(platform)
        if sha is None:
            raise RuntimeError(
                f"missing sha256 for {nix_key} {version} platform {platform}"
            )
        lines.append(f'{child_indent}"{platform}" = "{sha}";')
    lines.append(f"{indent}}};")
    return "\n".join(lines)


def _render_codex_sha_entry(
    indent: str,
    version: str,
    entries: dict[str, dict[str, str]],
) -> str:
    """Render one version block for codex-sources."""
    child_indent = indent + "  "
    grandchild = child_indent + "  "
    lines = [f'{indent}"{version}" = {{']
    for platform in ("darwin-arm64", "darwin-x64", "linux-arm64", "linux-x64"):
        entry = entries.get(platform)
        if entry is None or "target" not in entry or "sha256" not in entry:
            raise RuntimeError(
                f"missing sha256/target for codex {version} platform {platform}"
            )
        lines.append(f'{child_indent}"{platform}" = {{')
        lines.append(f'{grandchild}target = "{entry["target"]}";')
        lines.append(f'{grandchild}sha256 = "{entry["sha256"]}";')
        # Optional: only releases that publish the Code Mode host carry it.
        code_mode_host = entry.get(CODEX_CODE_MODE_HOST_NIX_KEY)
        if code_mode_host:
            lines.append(
                f'{grandchild}{CODEX_CODE_MODE_HOST_NIX_KEY} = "{code_mode_host}";'
            )
        lines.append(f"{child_indent}}};")
    lines.append(f"{indent}}};")
    return "\n".join(lines)


def _parse_existing_claude_sha(
    body: str,
) -> dict[str, dict[str, str]]:
    """
    Parse `claude-code-sha256`'s attrset body into
    {version: {platform: sha}}. Uses a regex scan; the file's shape is
    predictable (see the existing checked-in file).
    """
    result: dict[str, dict[str, str]] = {}
    ver_re = re.compile(
        r'"(?P<ver>[^"]+)"\s*=\s*\{(?P<inner>.*?)\}\s*;',
        re.DOTALL,
    )
    entry_re = re.compile(r'"(?P<plat>[^"]+)"\s*=\s*"(?P<sha>[0-9a-fA-F]+)"\s*;')
    for match in ver_re.finditer(body):
        ver = match.group("ver")
        inner = match.group("inner")
        platforms = {m.group("plat"): m.group("sha").lower() for m in entry_re.finditer(inner)}
        if platforms:
            result[ver] = platforms
    return result


def _parse_existing_codex_sources(body: str) -> dict[str, dict[str, dict[str, str]]]:
    """
    Parse `codex-sources`'s body into {version: {platform: {target,sha256}}}.
    """
    result: dict[str, dict[str, dict[str, str]]] = {}
    # First split into per-version blocks.  The overall shape is
    # "<VER>" = { "<PLAT>" = { target = "…"; sha256 = "…"; }; ... };
    # A regex with re.DOTALL that captures nested braces is fragile;
    # walk brace balance instead.
    i = 0
    ver_key_re = re.compile(r'"(?P<ver>[^"]+)"\s*=\s*\{')
    while True:
        m = ver_key_re.search(body, i)
        if not m:
            break
        ver = m.group("ver")
        depth = 0
        j = m.end() - 1
        while j < len(body):
            ch = body[j]
            if ch == "{":
                depth += 1
            elif ch == "}":
                depth -= 1
                if depth == 0:
                    break
            j += 1
        if j >= len(body):
            break
        inner = body[m.end():j]
        # Now inside `inner` we have per-platform sub-attrsets:
        #   "<plat>" = { target = "..."; sha256 = "..."; };
        platforms: dict[str, dict[str, str]] = {}
        pi = 0
        plat_re = re.compile(r'"(?P<plat>[^"]+)"\s*=\s*\{')
        while True:
            pm = plat_re.search(inner, pi)
            if not pm:
                break
            plat = pm.group("plat")
            pdepth = 0
            pj = pm.end() - 1
            while pj < len(inner):
                pch = inner[pj]
                if pch == "{":
                    pdepth += 1
                elif pch == "}":
                    pdepth -= 1
                    if pdepth == 0:
                        break
                pj += 1
            block = inner[pm.end():pj]
            target_m = re.search(r'target\s*=\s*"([^"]+)"', block)
            # Anchor on a word boundary so this does not also match the
            # `code-mode-host-sha256` attribute that may follow it.
            sha_m = re.search(r'(?<![\w-])sha256\s*=\s*"([0-9a-fA-F]+)"', block)
            code_mode_host_m = re.search(
                rf'{re.escape(CODEX_CODE_MODE_HOST_NIX_KEY)}\s*=\s*"([0-9a-fA-F]+)"',
                block,
            )
            if target_m and sha_m:
                platforms[plat] = {
                    "target": target_m.group(1),
                    "sha256": sha_m.group(1).lower(),
                }
                if code_mode_host_m:
                    platforms[plat][CODEX_CODE_MODE_HOST_NIX_KEY] = (
                        code_mode_host_m.group(1).lower()
                    )
            pi = pj + 1
        if platforms:
            result[ver] = platforms
        i = j + 1
    return result


def _rebuild_platform_sha_attrset(
    indent: str,
    entries: dict[str, dict[str, str]],
    nix_key: str = "claude-code-sha256",
    platforms: Sequence[str] = CLAUDE_SHA_PLATFORMS,
    sort_key=semver_key,
) -> str:
    """Rebuild a whole `<nix_key> = { "<version>" = { ... }; };` attrset."""
    inner = indent + "  "
    lines = [f"{indent}{nix_key} = {{"]
    for version in sorted(entries.keys(), key=sort_key):
        lines.append(
            _render_platform_sha_entry(
                inner, version, entries[version], platforms, nix_key
            )
        )
    lines.append(f"{indent}}};")
    return "\n".join(lines)


def _rebuild_codex_sources_attrset(
    indent: str,
    entries: dict[str, dict[str, dict[str, str]]],
) -> str:
    inner = indent + "  "
    lines = [f"{indent}codex-sources = {{"]
    for version in sorted(entries.keys(), key=semver_key):
        lines.append(_render_codex_sha_entry(inner, version, entries[version]))
    lines.append(f"{indent}}};")
    return "\n".join(lines)


# ---- newer nix shapes: "sources-asset" (github) and "npm-integrity" (npm) ----

def _render_sources_asset_entry(
    indent: str,
    version: str,
    tool: dict,
    entries: dict[str, dict[str, str]],
) -> str:
    """Render one version block for a `<slug>-sources` attrset carrying
    ``{ asset = "…"; sha256 = "…"; }`` per platform."""
    child_indent = indent + "  "
    grandchild = child_indent + "  "
    lines = [f'{indent}"{version}" = {{']
    for platform in tool["unix_targets"]:
        entry = entries.get(platform)
        if entry is None or "asset" not in entry or "sha256" not in entry:
            raise RuntimeError(
                f"missing asset/sha256 for {tool['tool_slug']} {version} "
                f"platform {platform}"
            )
        lines.append(f'{child_indent}"{platform}" = {{')
        lines.append(f'{grandchild}asset = "{entry["asset"]}";')
        lines.append(f'{grandchild}sha256 = "{entry["sha256"]}";')
        lines.append(f"{child_indent}}};")
    lines.append(f"{indent}}};")
    return "\n".join(lines)


def _parse_existing_sources_asset(body: str) -> dict[str, dict[str, dict[str, str]]]:
    """Parse a `<slug>-sources` body into {version: {platform: {asset,sha256}}}.
    Mirrors the codex-sources parser (brace-balanced walk)."""
    result: dict[str, dict[str, dict[str, str]]] = {}
    ver_key_re = re.compile(r'"(?P<ver>[^"]+)"\s*=\s*\{')
    i = 0
    while True:
        m = ver_key_re.search(body, i)
        if not m:
            break
        ver = m.group("ver")
        depth = 0
        j = m.end() - 1
        while j < len(body):
            ch = body[j]
            if ch == "{":
                depth += 1
            elif ch == "}":
                depth -= 1
                if depth == 0:
                    break
            j += 1
        if j >= len(body):
            break
        inner = body[m.end():j]
        platforms: dict[str, dict[str, str]] = {}
        pi = 0
        plat_re = re.compile(r'"(?P<plat>[^"]+)"\s*=\s*\{')
        while True:
            pm = plat_re.search(inner, pi)
            if not pm:
                break
            plat = pm.group("plat")
            pdepth = 0
            pj = pm.end() - 1
            while pj < len(inner):
                pch = inner[pj]
                if pch == "{":
                    pdepth += 1
                elif pch == "}":
                    pdepth -= 1
                    if pdepth == 0:
                        break
                pj += 1
            block = inner[pm.end():pj]
            asset_m = re.search(r'asset\s*=\s*"([^"]+)"', block)
            sha_m = re.search(r'sha256\s*=\s*"([0-9a-fA-F]+)"', block)
            if asset_m and sha_m:
                platforms[plat] = {
                    "asset": asset_m.group(1),
                    "sha256": sha_m.group(1).lower(),
                }
            pi = pj + 1
        if platforms:
            result[ver] = platforms
        i = j + 1
    return result


def _rebuild_sources_asset_attrset(
    indent: str,
    tool: dict,
    entries: dict[str, dict[str, dict[str, str]]],
) -> str:
    inner = indent + "  "
    lines = [f'{indent}{tool["nix_sha_key"]} = {{']
    for version in sorted(entries.keys(), key=semver_key):
        lines.append(_render_sources_asset_entry(inner, version, tool, entries[version]))
    lines.append(f"{indent}}};")
    return "\n".join(lines)


def _render_npm_platform_entry(
    indent: str,
    version: str,
    tool: dict,
    entries: dict[str, dict[str, str]],
) -> str:
    """Render one version block for a `copilot-sources`-style attrset carrying
    ``{ package = "…"; integrity = "…"; }`` per platform."""
    child_indent = indent + "  "
    grandchild = child_indent + "  "
    lines = [f'{indent}"{version}" = {{']
    for platform in tool["npm_platform_packages"]:
        entry = entries.get(platform)
        if entry is None or "package" not in entry or "integrity" not in entry:
            raise RuntimeError(
                f"missing package/integrity for {tool['tool_slug']} {version} "
                f"platform {platform}"
            )
        lines.append(f'{child_indent}"{platform}" = {{')
        lines.append(f'{grandchild}package = "{entry["package"]}";')
        lines.append(f'{grandchild}integrity = "{entry["integrity"]}";')
        lines.append(f"{child_indent}}};")
    lines.append(f"{indent}}};")
    return "\n".join(lines)


def _parse_existing_npm_platform(body: str) -> dict[str, dict[str, dict[str, str]]]:
    """Parse a `copilot-sources` body into {version:{platform:{package,integrity}}}."""
    result: dict[str, dict[str, dict[str, str]]] = {}
    ver_key_re = re.compile(r'"(?P<ver>[^"]+)"\s*=\s*\{')
    i = 0
    while True:
        m = ver_key_re.search(body, i)
        if not m:
            break
        ver = m.group("ver")
        depth = 0
        j = m.end() - 1
        while j < len(body):
            ch = body[j]
            if ch == "{":
                depth += 1
            elif ch == "}":
                depth -= 1
                if depth == 0:
                    break
            j += 1
        if j >= len(body):
            break
        inner = body[m.end():j]
        platforms: dict[str, dict[str, str]] = {}
        plat_re = re.compile(r'"(?P<plat>[^"]+)"\s*=\s*\{')
        pi = 0
        while True:
            pm = plat_re.search(inner, pi)
            if not pm:
                break
            plat = pm.group("plat")
            pdepth = 0
            pj = pm.end() - 1
            while pj < len(inner):
                pch = inner[pj]
                if pch == "{":
                    pdepth += 1
                elif pch == "}":
                    pdepth -= 1
                    if pdepth == 0:
                        break
                pj += 1
            block = inner[pm.end():pj]
            pkg_m = re.search(r'package\s*=\s*"([^"]+)"', block)
            integ_m = re.search(r'integrity\s*=\s*"([^"]+)"', block)
            if pkg_m and integ_m:
                platforms[plat] = {
                    "package": pkg_m.group(1),
                    "integrity": integ_m.group(1),
                }
            pi = pj + 1
        if platforms:
            result[ver] = platforms
        i = j + 1
    return result


def _rebuild_npm_platform_attrset(
    indent: str,
    tool: dict,
    entries: dict[str, dict[str, dict[str, str]]],
) -> str:
    inner = indent + "  "
    lines = [f'{indent}{tool["nix_sha_key"]} = {{']
    for version in sorted(entries.keys(), key=semver_key):
        lines.append(_render_npm_platform_entry(inner, version, tool, entries[version]))
    lines.append(f"{indent}}};")
    return "\n".join(lines)


def _parse_existing_npm(body: str) -> dict[str, str]:
    """Parse a `<slug>-npm` body into {version: integrity}."""
    result: dict[str, str] = {}
    for m in re.finditer(r'"(?P<ver>[^"]+)"\s*=\s*"(?P<sri>[^"]+)"\s*;', body):
        result[m.group("ver")] = m.group("sri")
    return result


def _rebuild_npm_attrset(
    indent: str,
    tool: dict,
    entries: dict[str, str],
) -> str:
    inner = indent + "  "
    lines = [f'{indent}{tool["nix_sha_key"]} = {{']
    for version in sorted(entries.keys(), key=semver_key):
        lines.append(f'{inner}"{version}" = "{entries[version]}";')
    lines.append(f"{indent}}};")
    return "\n".join(lines)


def _cursor_platform_sha256(sha_source: "ChecksumSource", version: str, platform: str) -> str:
    """sha256 (hex) of cursor's tarball for `version`/`platform`.

    Cache mode reads checksums.json under tool slug `cursor`; live mode downloads
    downloads.cursor.com/lab/<version>/<os>/<arch>/... and hashes it.
    """
    if sha_source._cache_dir is not None:  # noqa: SLF001 — same-module helper reuse
        value = sha_source.lookup_cached("cursor", version, platform)
        if value is None:
            raise RuntimeError(
                f"cache mode: no sha256 for cursor/{version}/{platform} in "
                f"{sha_source._cache_dir}/checksums.json"  # noqa: SLF001
            )
        return value
    url = CURSOR_DOWNLOAD_URL_TEMPLATE.format(version=version, url_path=CURSOR_PLATFORMS[platform])
    body = ChecksumSource._fetch_bytes(url)  # noqa: SLF001
    if body is None:
        raise RuntimeError(f"cursor asset not found: {url}")
    return hashlib.sha256(body).hexdigest()


def apply_cursor_nix_updates(
    nix_text: str,
    sha_source: "ChecksumSource",
    now: datetime,
    window_days: int,
    cache_dir: Optional[Path],
) -> Tuple[str, bool]:
    """Roll the cursor version list/default/sha256 in `nix_text` forward.

    Cursor is not a github/npm-channel tool: it lives only in agent-versions.nix,
    is discovered from the install page (latest build only), and is unix-only. Its
    sha attrset has the same per-version -> {platform: hex} shape as claude-code,
    so the claude sha renderers are reused. Returns (new_text, changed).
    """
    existing = parse_nix_string_list(nix_text, CURSOR_NIX_LIST_KEY)
    latest = (
        load_cached_cursor_latest(cache_dir)
        if cache_dir is not None
        else fetch_cursor_latest_version()
    )
    new_versions = prune_cursor_versions(discover_cursor_versions(latest, existing), now, window_days)
    if new_versions == existing:
        return nix_text, False

    nix_text = rewrite_nix_string_list(nix_text, CURSOR_NIX_LIST_KEY, new_versions)

    sha_start, sha_end, indent = _find_nix_attrset(nix_text, CURSOR_NIX_SHA_KEY)
    sha_body_start = nix_text.find("{", sha_start) + 1
    sha_body = nix_text[sha_body_start:sha_end - 2]
    entries = _parse_existing_claude_sha(sha_body)
    keep = set(new_versions)
    for stale in [v for v in entries if v not in keep]:
        entries.pop(stale, None)
    for version in new_versions:
        if version not in entries:
            entries[version] = {
                platform: _cursor_platform_sha256(sha_source, version, platform)
                for platform in CURSOR_PLATFORMS
            }
    rebuilt = _rebuild_platform_sha_attrset(
        indent,
        entries,
        nix_key=CURSOR_NIX_SHA_KEY,
        platforms=list(CURSOR_PLATFORMS),
        sort_key=cursor_version_key,
    )
    nix_text = nix_text[:sha_start] + rebuilt + nix_text[sha_end:]

    newest = sorted(new_versions, key=cursor_version_key)[-1]
    nix_text = rewrite_nix_string_scalar(nix_text, CURSOR_NIX_DEFAULT_KEY, newest)
    return nix_text, True


def _grok_platform_sha256(sha_source: "ChecksumSource", version: str, platform: str) -> str:
    """sha256 (hex) of grok's bare per-platform binary for `version`/`platform`.

    Cache mode reads checksums.json under tool slug `grok`; live mode downloads
    x.ai/cli/grok-<version>-<platform> and hashes it.
    """
    if sha_source._cache_dir is not None:  # noqa: SLF001 — same-module helper reuse
        value = sha_source.lookup_cached("grok", version, platform)
        if value is None:
            raise RuntimeError(
                f"cache mode: no sha256 for grok/{version}/{platform} in "
                f"{sha_source._cache_dir}/checksums.json"  # noqa: SLF001
            )
        return value
    url = GROK_DOWNLOAD_URL_TEMPLATE.format(version=version, platform=platform)
    body = ChecksumSource._fetch_bytes(url)  # noqa: SLF001
    if body is None:
        raise RuntimeError(f"grok asset not found: {url}")
    return hashlib.sha256(body).hexdigest()


def apply_grok_nix_updates(
    nix_text: str,
    sha_source: "ChecksumSource",
    cache_dir: Optional[Path],
) -> Tuple[str, bool]:
    """Roll the grok version list/default/sha256 in `nix_text` forward.

    Grok (xAI) is a vendor-CDN, nix-only tool with no release feed and NO
    per-version publish dates. Discovery reads the stable channel pointer and
    enumerates the newest current-minor patches; pruning drops any version
    outside the current minor (xAI purges old minors → 404) and caps to the
    forward-capture window. Its sha attrset has the same per-version ->
    {platform: hex} shape as claude-code/cursor, so those renderers are reused.
    Returns (new_text, changed).
    """
    existing = parse_nix_string_list(nix_text, GROK_NIX_LIST_KEY)
    if cache_dir is not None:
        stable = load_cached_grok_stable(cache_dir)
        available = load_cached_grok_available(cache_dir)
        if available is None and stable is not None:
            available = enumerate_grok_recent(stable, probe=lambda *_a, **_k: False)
            if stable not in available:
                available = sorted({*available, stable}, key=grok_version_key)
    else:
        stable = fetch_grok_stable_version()
        available = enumerate_grok_recent(stable) if stable else []

    current_minor = grok_minor(stable) if stable else None
    new_versions = prune_grok_versions(
        discover_grok_versions(available or [], existing), current_minor
    )
    if not new_versions or new_versions == existing:
        return nix_text, False

    nix_text = rewrite_nix_string_list(nix_text, GROK_NIX_LIST_KEY, new_versions)

    sha_start, sha_end, indent = _find_nix_attrset(nix_text, GROK_NIX_SHA_KEY)
    sha_body_start = nix_text.find("{", sha_start) + 1
    sha_body = nix_text[sha_body_start:sha_end - 2]
    entries = _parse_existing_claude_sha(sha_body)
    keep = set(new_versions)
    for stale in [v for v in entries if v not in keep]:
        entries.pop(stale, None)
    for version in new_versions:
        if version not in entries:
            entries[version] = {
                platform: _grok_platform_sha256(sha_source, version, platform)
                for platform in GROK_PLATFORMS
            }
    rebuilt = _rebuild_platform_sha_attrset(
        indent,
        entries,
        nix_key=GROK_NIX_SHA_KEY,
        platforms=GROK_PLATFORMS,
        sort_key=grok_version_key,
    )
    nix_text = nix_text[:sha_start] + rebuilt + nix_text[sha_end:]

    default = stable if stable in new_versions else sorted(new_versions, key=grok_version_key)[-1]
    nix_text = rewrite_nix_string_scalar(nix_text, GROK_NIX_DEFAULT_KEY, default)
    return nix_text, True


def apply_amp_nix_updates(
    nix_text: str,
    sha_source: "ChecksumSource",
    now: datetime,
    window_days: int,
    cache_dir: Optional[Path],
) -> Tuple[str, bool]:
    """Roll the amp version list/default/sha in `nix_text` forward (nix-only).

    Amp (Sourcegraph) is a continuous-deployment npm agent tracked with a
    cadence-capped window (latest-per-day + dist-tags.latest; see
    AMP_WINDOW_CADENCE). It is nix-only (no Windows DIY env) and uses the same
    per-platform "npm-platform" sha shape as copilot (``amp-sources`` =
    {ver:{plat:{package,integrity}}}), so the copilot renderers are reused via a
    synthetic tool dict. Returns (new_text, changed).
    """
    doc = load_amp_packument(cache_dir)
    if doc is None:
        return nix_text, False
    existing = parse_nix_string_list(nix_text, AMP_NIX_LIST_KEY)
    capped = amp_cadence_versions(doc, now, window_days)
    new_versions = prune_amp_versions(
        discover_amp_versions(capped, existing), doc, now, window_days
    )
    if not new_versions or new_versions == existing:
        return nix_text, False

    # Synthetic tool dict so the generic npm-platform renderers apply verbatim.
    amp_tool = {
        "tool_slug": "amp",
        "sha_shape": "npm-platform",
        "nix_sha_key": AMP_NIX_SHA_KEY,
        "npm_platform_packages": AMP_NPM_PLATFORM_PACKAGES,
        "releases_url": None,
    }

    nix_text = _replace_nix_list(nix_text, AMP_NIX_LIST_KEY, new_versions)
    # _replace_nix_list sorts by semver_key, which is wrong for amp; re-render the
    # list in amp chronological order.
    nix_text = rewrite_nix_string_list(
        nix_text, AMP_NIX_LIST_KEY, sorted(new_versions, key=amp_version_key)
    )

    sha_start, sha_end, indent = _find_nix_attrset(nix_text, AMP_NIX_SHA_KEY)
    sha_body_start = nix_text.find("{", sha_start) + 1
    sha_body = nix_text[sha_body_start:sha_end - 2]
    plat_entries = _parse_existing_npm_platform(sha_body)
    keep = set(new_versions)
    for stale in [v for v in plat_entries if v not in keep]:
        plat_entries.pop(stale, None)
    for version in new_versions:
        if version not in plat_entries:
            block: dict[str, dict[str, str]] = {}
            for plat, pkg in AMP_NPM_PLATFORM_PACKAGES.items():
                block[plat] = {
                    "package": pkg,
                    "integrity": sha_source.sha256(amp_tool, version, plat),
                }
            plat_entries[version] = block
    # Render sha entries in amp chronological order.
    ordered = {
        v: plat_entries[v] for v in sorted(plat_entries.keys(), key=amp_version_key)
    }
    rebuilt = _rebuild_npm_platform_attrset(indent, amp_tool, ordered)
    nix_text = nix_text[:sha_start] + rebuilt + nix_text[sha_end:]

    latest = (doc.get("dist-tags", {}) or {}).get("latest")
    default = latest if latest in new_versions else sorted(new_versions, key=amp_version_key)[-1]
    nix_text = rewrite_nix_string_scalar(nix_text, AMP_NIX_DEFAULT_KEY, default)
    return nix_text, True


def apply_nix_updates(
    nix_text: str,
    tool: dict,
    new_versions: Sequence[str],
    additions: Sequence[str],
    removals: Sequence[str],
    sha_source: ChecksumSource,
) -> str:
    """Rewrite the tool's list, plural sha attrset, and default in nix_text."""
    # 1. Replace the plural version list.
    nix_text = _replace_nix_list(nix_text, tool["nix_list_key"], new_versions)

    # 2. Rebuild the sha attrset.
    sha_start, sha_end, indent = _find_nix_attrset(nix_text, tool["nix_sha_key"])
    sha_body_start = nix_text.find("{", sha_start) + 1
    sha_body = nix_text[sha_body_start:sha_end - 2]  # strip trailing "};"

    shape = tool.get("sha_shape")
    if shape == "npm-integrity":
        npm_entries = _parse_existing_npm(sha_body)
        for r in removals:
            npm_entries.pop(r, None)
        for v in new_versions:
            if v not in npm_entries:
                npm_entries[v] = sha_source.sha256(tool, v, "npm")
        rebuilt = _rebuild_npm_attrset(indent, tool, npm_entries)
        nix_text = nix_text[:sha_start] + rebuilt + nix_text[sha_end:]
        return nix_text
    if shape == "sources-asset":
        src_entries = _parse_existing_sources_asset(sha_body)
        for r in removals:
            src_entries.pop(r, None)
        for v in new_versions:
            if v not in src_entries:
                block: dict[str, dict[str, str]] = {}
                for plat, asset in tool["unix_targets"].items():
                    block[plat] = {
                        "asset": asset,
                        "sha256": sha_source.sha256(tool, v, plat),
                    }
                src_entries[v] = block
        rebuilt = _rebuild_sources_asset_attrset(indent, tool, src_entries)
        nix_text = nix_text[:sha_start] + rebuilt + nix_text[sha_end:]
        return nix_text
    if shape == "npm-platform":
        plat_entries = _parse_existing_npm_platform(sha_body)
        for r in removals:
            plat_entries.pop(r, None)
        for v in new_versions:
            if v not in plat_entries:
                block: dict[str, dict[str, str]] = {}
                for plat, pkg in tool["npm_platform_packages"].items():
                    block[plat] = {
                        "package": pkg,
                        "integrity": sha_source.sha256(tool, v, plat),
                    }
                plat_entries[v] = block
        rebuilt = _rebuild_npm_platform_attrset(indent, tool, plat_entries)
        nix_text = nix_text[:sha_start] + rebuilt + nix_text[sha_end:]
        return nix_text

    if tool["tool_slug"] == "claude-code":
        entries = _parse_existing_claude_sha(sha_body)
        for r in removals:
            entries.pop(r, None)
        # For any new_versions missing an entry (including additions), fetch.
        for v in new_versions:
            if v not in entries:
                entries[v] = {
                    plat: sha_source.sha256(tool, v, plat) for plat in tool["unix_targets"]
                }
        rebuilt = _rebuild_platform_sha_attrset(
            indent, entries, nix_key=tool["nix_sha_key"]
        )
    else:
        entries = _parse_existing_codex_sources(sha_body)
        for r in removals:
            entries.pop(r, None)
        for v in new_versions:
            if v not in entries:
                block: dict[str, dict[str, str]] = {}
                for plat, target in tool["unix_targets"].items():
                    block[plat] = {
                        "target": target,
                        "sha256": sha_source.sha256(tool, v, plat),
                    }
                entries[v] = block
            # Backfill the optional Code Mode host digest for entries recorded
            # before this attribute existed. Releases that never published the
            # asset stay without it, and re-probing them costs no download (see
            # ChecksumSource.optional_asset_sha256).
            for plat, platform_entry in entries[v].items():
                if CODEX_CODE_MODE_HOST_NIX_KEY in platform_entry:
                    continue
                code_mode_host = sha_source.codex_code_mode_host_sha256(
                    tool, v, plat, platform_entry["target"]
                )
                if code_mode_host:
                    platform_entry[CODEX_CODE_MODE_HOST_NIX_KEY] = code_mode_host
        rebuilt = _rebuild_codex_sources_attrset(indent, entries)

    nix_text = nix_text[:sha_start] + rebuilt + nix_text[sha_end:]
    return nix_text


# ─────────────────────────────────────────────────────────────────────────
# Main driver
# ─────────────────────────────────────────────────────────────────────────


def _load_releases(tool: dict, cache_dir: Path | None) -> list[dict]:
    # Channel-aware (github-release / npm) + tolerant of missing cache fixtures.
    return load_releases(tool, cache_dir)


def _plan_tool(
    env_lines: Sequence[str],
    tool: dict,
    releases: Iterable[dict],
    now: datetime,
    window_days: int,
) -> dict:
    """Compute additions, removals, warnings for one tool without mutating anything."""
    in_window, out_of_window = classify_release_versions(releases, now, window_days)
    current = parse_versions_list(env_lines, tool["env_key"])
    current_set = set(current)
    in_window_set = set(in_window)
    out_of_window_set = set(out_of_window)

    additions = sorted(in_window_set - current_set, key=semver_key)
    removals = sorted(current_set & out_of_window_set, key=semver_key)
    new_versions = sorted((current_set | in_window_set) - out_of_window_set, key=semver_key)

    singular_key = tool["singular_env_key"]
    singular = parse_env_scalar(env_lines, singular_key)
    singular_stale = False
    if singular and singular in out_of_window_set:
        singular_stale = True

    return {
        "tool": tool,
        "additions": additions,
        "removals": removals,
        "new_versions": new_versions,
        "current": current,
        "singular_value": singular,
        "singular_stale": singular_stale,
    }


def _fmt_planline(plan: dict) -> str:
    tool = plan["tool"]["tool_slug"]
    parts = []
    if plan["additions"]:
        parts.append(f"add {plan['additions']}")
    if plan["removals"]:
        parts.append(f"remove {plan['removals']}")
    if not parts:
        parts.append("no changes")
    return f"  {tool}: {'; '.join(parts)}"


def stale_pin_warning(tool: dict, singular_value: str, window_days: int) -> str:
    """
    Render the operator-facing message for a singular pin that has fallen out
    of the rolling window.

    Kept separate from ``main`` so every tool shape stays exercised by tests:
    the npm-channel tools (gemini, qwen, copilot) carry no un-versioned
    ``<TOOL>_SHA256_<TARGET>`` env keys, so naming them unconditionally used to
    raise ``KeyError: 'env_sha_prefix'`` and crash the workflow exactly when it
    was trying to page a human.
    """
    singular_key = tool["singular_env_key"]
    env_sha_prefix = tool.get("env_sha_prefix")
    sha_hint = (
        f" + the matching un-versioned {env_sha_prefix}_<TARGET> keys"
        if env_sha_prefix
        else ""
    )
    return (
        f"WARNING: {singular_key}={singular_value} ({tool['tool_slug']}) is "
        f"outside the {window_days}-day rolling window; refusing to auto-bump "
        "the singular pin. A human must roll it forward: pick a fresh "
        f"in-window version, update {singular_key}{sha_hint} and the "
        f"{tool['nix_default_key']} pin in nix/agent-versions.nix, then re-run "
        "this workflow."
    )


# The nix-only agents. They have no entry in TOOLS — their versions come from a
# vendor CDN, an npm cadence window, or a hand-maintained list rather than from
# the github/npm release-feed machinery the TOOLS loop drives — so the stale
# singular-pin guard in _plan_tool never saw them. Their pins can fall out of
# the window exactly the way a TOOLS pin can, and DIY_AMP_VERSION duly did,
# with the script exiting 2 ("changes applied") instead of 3 ("page a human").
#
# Each entry names the window list and the pins that must sit inside it: the
# nix default every consumer resolves through, and the Windows DIY singular
# pin where the agent has one (only amp does today; the others are checked by
# key so adding one later is a one-line change here).
CHANNEL_TOOLS: Sequence[dict] = (
    {
        "tool_slug": "amp",
        "nix_list_key": AMP_NIX_LIST_KEY,
        "nix_default_key": AMP_NIX_DEFAULT_KEY,
        "singular_env_key": "DIY_AMP_VERSION",
    },
    {
        "tool_slug": "cursor",
        "nix_list_key": CURSOR_NIX_LIST_KEY,
        "nix_default_key": CURSOR_NIX_DEFAULT_KEY,
        "singular_env_key": "DIY_CURSOR_VERSION",
    },
    {
        "tool_slug": "grok",
        "nix_list_key": GROK_NIX_LIST_KEY,
        "nix_default_key": GROK_NIX_DEFAULT_KEY,
        "singular_env_key": "DIY_GROK_VERSION",
    },
    {
        "tool_slug": "agy",
        "nix_list_key": AGY_NIX_LIST_KEY,
        "nix_default_key": AGY_NIX_DEFAULT_KEY,
        "singular_env_key": "DIY_AGY_VERSION",
    },
)


def channel_stale_pin_warning(
    tool: dict, pin_key: str, pin_value: str, pin_file: str, window: Sequence[str]
) -> str:
    """The operator-facing message for a nix-only agent's pin that has fallen
    out of its window. Mirrors ``stale_pin_warning`` for the TOOLS path."""
    newest = window[-1] if window else "<the window is empty>"
    return (
        f"WARNING: {pin_key}={pin_value} ({tool['tool_slug']}) is not in the "
        f"{tool['nix_list_key']} window in nix/agent-versions.nix; refusing to "
        f"auto-bump the pin. A human must roll it forward: pick a fresh "
        f"in-window version (newest is {newest}) and update {pin_key} in "
        f"{pin_file}, then re-run this workflow."
    )


def channel_stale_pins(env_lines: Sequence[str], nix_text: str) -> list[str]:
    """Warnings for every nix-only agent pin that sits outside its window.

    ``nix_text`` is the text the run is ABOUT to write, so a pin the channel
    updates just rolled past is caught on the same run rather than the next
    one. An agent with no window list in this file is skipped: the scratch
    fixtures the tests build contain only the agents under test.
    """
    warnings: list[str] = []
    for tool in CHANNEL_TOOLS:
        window = parse_nix_string_list(nix_text, tool["nix_list_key"])
        if not window:
            continue
        in_window = set(window)
        default = parse_nix_string_scalar(nix_text, tool["nix_default_key"])
        if default and default not in in_window:
            warnings.append(
                channel_stale_pin_warning(
                    tool,
                    tool["nix_default_key"],
                    default,
                    "nix/agent-versions.nix",
                    window,
                )
            )
        singular = parse_env_scalar(env_lines, tool["singular_env_key"])
        if singular and singular not in in_window:
            warnings.append(
                channel_stale_pin_warning(
                    tool,
                    tool["singular_env_key"],
                    singular,
                    "scripts/windows-devenv/toolchain-versions.env",
                    window,
                )
            )
    return warnings


def parse_args(argv: Sequence[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description=(
            "Update DIY_{CLAUDE_CODE,CODEX}_VERSIONS + per-version SHA256 keys "
            "in toolchain-versions.env and mirror the changes in "
            "nix/agent-versions.nix."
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
        help=f"Path to agent-versions.nix (default: {DEFAULT_NIX_FILE}).",
    )
    parser.add_argument(
        "--cache",
        type=Path,
        default=None,
        help=(
            "Offline mode: reads <cache>/{claude-code,codex}-releases.json for "
            "the release feed and <cache>/checksums.json for per-target sha256s."
        ),
    )
    parser.add_argument(
        "--now",
        type=str,
        default=None,
        help="Pin the reference 'now' as an ISO8601 timestamp (default: system UTC).",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help=(
            "Print the planned edits to stdout without touching any files. "
            "Exit code semantics unchanged (0/2/3)."
        ),
    )
    parser.add_argument(
        "--window-days",
        type=int,
        default=WINDOW_DAYS,
        help=f"Rolling support window in days (default: {WINDOW_DAYS}).",
    )
    parser.add_argument(
        "--agents",
        type=str,
        default=None,
        help=(
            "Comma-separated tool slugs to restrict the run to (e.g. "
            "'goose,opencode,gemini'). Default: all tools. Mirrors the M8 "
            "workflow's `agents` dispatch input; useful to populate the new "
            "channels without touching claude-code/codex."
        ),
    )
    return parser.parse_args(argv)


def main(argv: Sequence[str] | None = None) -> int:
    args = parse_args(argv if argv is not None else sys.argv[1:])

    # --now takes precedence; then AGENT_HARBOR_NOW env var (set by the M8
    # workflow when a scheduled run needs a pinned "now" for debugging);
    # then system UTC.
    if args.now:
        now = parse_iso8601(args.now)
    elif os.environ.get("AGENT_HARBOR_NOW"):
        now = parse_iso8601(os.environ["AGENT_HARBOR_NOW"])
    else:
        now = datetime.now(timezone.utc)

    env_lines_original = read_env_file(args.env_file)
    nix_text_original = args.nix_file.read_text(encoding="utf-8")

    selected = None
    if args.agents:
        selected = {s.strip() for s in args.agents.split(",") if s.strip()}
        unknown = selected - {t["tool_slug"] for t in TOOLS}
        if unknown:
            print(f"unknown agent slug(s): {sorted(unknown)}", file=sys.stderr)
            return 1
    tools = [t for t in TOOLS if selected is None or t["tool_slug"] in selected]

    # PHASE 1: plan without writing.
    plans = []
    for tool in tools:
        releases = _load_releases(tool, args.cache)
        plans.append(_plan_tool(env_lines_original, tool, releases, now, args.window_days))

    # If any singular pin is stale we page BEFORE writing anything, per M8.
    stale_pins = [p for p in plans if p["singular_stale"]]
    if stale_pins:
        for plan in stale_pins:
            print(
                stale_pin_warning(
                    plan["tool"], plan["singular_value"], args.window_days
                ),
                file=sys.stderr,
            )
        # Still print any concurrent changes we would have made, for context.
        for plan in plans:
            print(_fmt_planline(plan), file=sys.stderr)
        return 3

    # PHASE 2: apply.
    env_lines = list(env_lines_original)
    nix_text = nix_text_original
    changes_made = False

    sha_source = ChecksumSource(args.cache)

    for plan in plans:
        tool = plan["tool"]
        if plan["current"] == plan["new_versions"] and not plan["additions"] and not plan["removals"]:
            continue
        changes_made = True
        env_lines = apply_env_updates(
            env_lines,
            tool,
            plan["new_versions"],
            plan["additions"],
            plan["removals"],
            sha_source,
        )
        nix_text = apply_nix_updates(
            nix_text,
            tool,
            plan["new_versions"],
            plan["additions"],
            plan["removals"],
            sha_source,
        )

    # Cursor is a non-github/npm, nix-only tool handled outside the TOOLS loop
    # (no release feed — discovered from the vendor install page).
    nix_text, cursor_changed = apply_cursor_nix_updates(
        nix_text, sha_source, now, args.window_days, args.cache
    )
    if cursor_changed:
        changes_made = True

    # Grok is likewise a non-github/npm, nix-only tool handled outside the TOOLS
    # loop (vendor CDN, no release feed and no per-version publish dates —
    # discovered from the stable channel pointer + a current-minor patch probe).
    nix_text, grok_changed = apply_grok_nix_updates(nix_text, sha_source, args.cache)
    if grok_changed:
        changes_made = True

    # Amp is likewise a nix-only agent handled outside the TOOLS loop: a
    # continuous-deployment npm agent tracked with a cadence-capped window
    # (latest-per-day + dist-tags.latest; see AMP_WINDOW_CADENCE).
    nix_text, amp_changed = apply_amp_nix_updates(
        nix_text, sha_source, now, args.window_days, args.cache
    )
    if amp_changed:
        changes_made = True

    # The nix-only agents' pins are checked against the window this run is
    # about to write — after the channel applies have rolled it forward, but
    # before anything is written, so a stale pin still pages a human with every
    # file untouched (the M8 contract the TOOLS path already honours).
    channel_warnings = channel_stale_pins(env_lines_original, nix_text)
    if channel_warnings:
        for warning in channel_warnings:
            print(warning, file=sys.stderr)
        for plan in plans:
            print(_fmt_planline(plan), file=sys.stderr)
        return 3

    if not changes_made:
        print(
            "# No changes: DIY_{CLAUDE_CODE,CODEX}_VERSIONS + nix/agent-versions.nix "
            f"already reflect the last {args.window_days} days of releases."
        )
        return 0

    if args.dry_run:
        env_diff = _unified_diff(
            env_lines_original, env_lines, args.env_file, "toolchain-versions.env"
        )
        nix_diff = _unified_diff_str(
            nix_text_original, nix_text, args.nix_file, "agent-versions.nix"
        )
        for plan in plans:
            print(_fmt_planline(plan))
        sys.stdout.write(env_diff)
        sys.stdout.write(nix_diff)
        return 2

    _write_file(args.env_file, "".join(env_lines))
    _write_file(args.nix_file, nix_text)
    return 2


def _unified_diff(
    a: Sequence[str],
    b: Sequence[str],
    path: Path,
    label: str,
) -> str:
    try:
        rel = path.relative_to(REPO_ROOT).as_posix()
    except ValueError:
        rel = str(path)
    diff = difflib.unified_diff(a, b, fromfile=f"a/{rel}", tofile=f"b/{rel}")
    text = "".join(diff)
    if text and not text.endswith("\n"):
        text += "\n"
    return text


def _unified_diff_str(
    a_text: str,
    b_text: str,
    path: Path,
    label: str,
) -> str:
    return _unified_diff(
        a_text.splitlines(keepends=True),
        b_text.splitlines(keepends=True),
        path,
        label,
    )


def _write_file(path: Path, text: str) -> None:
    tmp = path.with_suffix(path.suffix + ".tmp-update-agent-versions")
    # newline="" suppresses Python's Windows text-mode "\n" -> "\r\n"
    # translation. Without it this rewrote all 561 lines of
    # scripts/windows-devenv/toolchain-versions.env on every Windows run,
    # which is the CRLF churn .gitattributes and the check-crlf hook exist to
    # stop. The text already carries the terminators it wants.
    with tmp.open("w", encoding="utf-8", newline="") as handle:
        handle.write(text)
    os.replace(tmp, path)


if __name__ == "__main__":
    raise SystemExit(main())
