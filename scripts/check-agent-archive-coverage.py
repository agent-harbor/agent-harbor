#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
Multi-Version-Agent-Compatibility M6 + M7 coverage gate.

Every claude-code and codex version enumerated by the rolling two-month
compatibility window (see the milestone file
``specs/Public/Multi-Version-Agent-Compatibility.milestones.org``) MUST
have a recorded scenario archive at
``agent-requests/<tool>/<version>/tools.json``.  Without it, M4's
generator tests would fail at run time with a "record via
``just record-agent-archive <tool> <version>``" hint.  This script
front-loads that check to lint time so the coverage gap surfaces before
tests even start.

Shared invariant across arms (M7).  The star topology has TWO test arms
that iterate every installed version:

  * ``session_file_ahr_agreement.rs`` (record arm, M4) — reads
    ``agent-requests/<tool>/<version>/tools.json`` as the expected
    scenario baseline.
  * ``resume_from_ahr_matrix.rs``     (resume arm, M7) — records fresh
    via mock-agent, converts AHR to native, seeds the resume session,
    and verifies the first LLM request.  The archive dir is used only
    as the "was this version covered?" gate; the resume assertions
    themselves consume no per-version fixture.

Both arms therefore depend on the SAME per-version fixture shape — a
single ``tools.json`` — so one archive-coverage check is enough.  If a
future refactor adds resume-specific fixtures (e.g. a
``resume.json``), extend ``missing_archives`` to require both shapes.

The tool versions are sourced from two files:

* ``scripts/windows-devenv/toolchain-versions.env`` — the shell-style
  env file consumed by ``windows-diy-sync.ps1``.  We parse the
  ``DIY_CLAUDE_CODE_VERSIONS`` and ``DIY_CODEX_VERSIONS`` values via a
  simple line-oriented scan.
* ``nix/agent-versions.nix`` — the Nix attrset mirror consumed by
  ``nix/package-sets/tools.nix``.  We parse the ``claude-code`` and
  ``codex`` list literals via a regex.  A full Nix AST parser is
  overkill for this file's constrained shape.

The union of the two lists is what M4 iterates: a Windows shard sees the
env-file values, a Nix shard sees the Nix-file values, and both must
compile against the same ``agent-requests/`` tree.  Any version listed
in either source without a matching ``tools.json`` fails the gate.

On success the script prints ``ok`` and exits 0; on failure it prints
one line per missing archive followed by an actionable ``just
record-agent-archive <tool> <version>`` hint and exits 1.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path
from typing import Iterable, Sequence

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_ENV_FILE = REPO_ROOT / "scripts" / "windows-devenv" / "toolchain-versions.env"
DEFAULT_NIX_FILE = REPO_ROOT / "nix" / "agent-versions.nix"
DEFAULT_ARCHIVES_DIR = REPO_ROOT / "agent-requests"

# Maps the (env_key, nix_attr) pair to the agent-requests slug that the
# archive lives under. The env key names and nix attribute names differ
# by design: env is shell-style ALL_CAPS, nix is kebab-case.
TOOLS: Sequence[tuple[str, str, str]] = (
    ("DIY_CLAUDE_CODE_VERSIONS", "claude-code", "claude-code"),
    ("DIY_CODEX_VERSIONS", "codex", "codex"),
    # opencode is a Nix-only agent: it has no Windows DIY sync, so the env-file
    # key is absent (parse_env_versions returns []) and the version list comes
    # solely from the `opencode` attr in nix/agent-versions.nix.
    ("DIY_OPENCODE_VERSIONS", "opencode", "opencode"),
    # goose is likewise a Nix-only agent (no Windows DIY sync); its version list
    # comes solely from the `goose` attr in nix/agent-versions.nix.
    ("DIY_GOOSE_VERSIONS", "goose", "goose"),
    # gemini is likewise a Nix-only agent (no Windows DIY sync); its version list
    # comes solely from the `gemini` attr in nix/agent-versions.nix.
    ("DIY_GEMINI_VERSIONS", "gemini", "gemini"),
    # qwen (a Gemini CLI fork) is likewise a Nix-only agent (no Windows DIY sync);
    # its version list comes solely from the `qwen` attr in nix/agent-versions.nix.
    ("DIY_QWEN_VERSIONS", "qwen", "qwen"),
    # copilot (GitHub Copilot CLI) is likewise a Nix-only agent (no Windows DIY
    # sync); its version list comes solely from the `copilot` attr in
    # nix/agent-versions.nix.
    ("DIY_COPILOT_VERSIONS", "copilot", "copilot"),
    # amp (Sourcegraph Amp) is likewise a Nix-only agent (no Windows DIY sync);
    # its version list comes solely from the `amp` attr in
    # nix/agent-versions.nix (a cadence-capped latest-per-day slice — see
    # AMP_WINDOW_CADENCE in scripts/agent_versions_common.py).
    ("DIY_AMP_VERSIONS", "amp", "amp"),
    # grok (xAI CLI) is likewise a Nix-only agent (vendor CDN, no Windows DIY
    # sync); its version list comes solely from the `grok` attr in
    # nix/agent-versions.nix (a forward-capture slice of the current minor).
    ("DIY_GROK_VERSIONS", "grok", "grok"),
)

# Agents intentionally EXEMPT from the request-archive coverage gate, mapped to
# the documented rationale. This is an EXPLICIT, logged exemption — not a silent
# omission from ``TOOLS`` — so the coverage rationale is auditable at lint time.
#
# cursor (Cursor CLI / cursor-agent): cursor speaks its OWN Connect/protobuf wire
# (`agent.v1.AgentService/RunSSE`) and carries its tool schema CLIENT-SIDE — it
# never emits an OpenAI/Anthropic-shaped `tools` request on the wire — so
# `scripts/extract-agent-request.py` / `capture-agent-archives.sh` cannot produce
# a cursor request archive the way amp/copilot/codex do. Fabricating one would be
# a lie about the wire. Cursor's per-version agreement is instead asserted on the
# ScenarioExpectation basis (`session_file_agreement_cursor` in
# session_file_ahr_agreement.rs) via the transparent connect-redirect MITM plus
# the proxy→AHR tool-event broadcast (`cursor_proto` mock), which pins
# `agent_archive_dir: None` and skips the M4 archive-existence pre-check.
EXEMPT_TOOLS: Sequence[tuple[str, str]] = (
    (
        "cursor",
        "client-side tool schema; no wire-logged OpenAI/Anthropic tools request. "
        "Agreement asserted via ScenarioExpectation + proxy→AHR broadcast "
        "(session_file_agreement_cursor), not a request archive.",
    ),
)

# Match a Nix list literal like `foo = [ "1.2.3" "4.5.6" ];`. The value
# capture is intentionally non-greedy so we stop at the closing bracket
# on the same or a later line. Multiline mode lets `.` cross newlines.
_NIX_LIST_RE = re.compile(
    r'^\s*(?P<key>[a-zA-Z_][a-zA-Z0-9_-]*)\s*=\s*\[(?P<body>.*?)\]\s*;',
    re.MULTILINE | re.DOTALL,
)


def parse_env_versions(env_path: Path, key: str) -> list[str]:
    """Extract the comma-separated list assigned to ``key`` in a shell env file.

    Ignores lines starting with ``#`` and blank lines. Returns an empty
    list if the key is present but empty, or if the key is missing entirely
    (callers can distinguish the two by asking whether the key was found).
    """
    prefix = f"{key}="
    for raw_line in env_path.read_text(encoding="utf-8").splitlines():
        stripped = raw_line.lstrip()
        if not stripped or stripped.startswith("#"):
            continue
        stripped = stripped.rstrip()
        if stripped.startswith(prefix):
            value = stripped[len(prefix):].strip()
            if not value:
                return []
            return [v.strip() for v in value.split(",") if v.strip()]
    return []


def parse_nix_versions(nix_path: Path, key: str) -> list[str]:
    """Extract the list of strings assigned to ``key`` in the Nix attrset."""
    text = nix_path.read_text(encoding="utf-8")
    for match in _NIX_LIST_RE.finditer(text):
        if match.group("key") != key:
            continue
        body = match.group("body")
        # Match every double-quoted string literal in the list body. Nix
        # supports ``''..''`` strings too but the version file uses double
        # quotes throughout by convention.
        return re.findall(r'"([^"]+)"', body)
    return []


def collect_versions(
    env_path: Path,
    nix_path: Path,
) -> dict[str, set[str]]:
    """Return {tool_slug: {version, ...}} unioned across env + Nix sources."""
    versions: dict[str, set[str]] = {}
    for env_key, nix_key, slug in TOOLS:
        env_versions = parse_env_versions(env_path, env_key)
        nix_versions = parse_nix_versions(nix_path, nix_key)
        versions[slug] = set(env_versions) | set(nix_versions)
    return versions


def missing_archives(
    versions: dict[str, set[str]],
    archives_dir: Path,
) -> list[tuple[str, str, Path]]:
    """Return [(tool_slug, version, expected_path), ...] for missing archives."""
    missing: list[tuple[str, str, Path]] = []
    for tool_slug, tool_versions in versions.items():
        for version in sorted(tool_versions, key=semver_key):
            archive_path = archives_dir / tool_slug / version / "tools.json"
            if not archive_path.is_file():
                missing.append((tool_slug, version, archive_path))
    return missing


def semver_key(version: str) -> tuple[int, ...]:
    """Best-effort numeric sort key. Falls back to a tail of infinity on
    non-numeric segments so mixed semver / opaque tags still sort stably."""
    key: list[int] = []
    for part in version.split("."):
        try:
            key.append(int(part))
        except ValueError:
            key.append(sys.maxsize)
    return tuple(key)


def format_missing_report(
    missing: Iterable[tuple[str, str, Path]],
    archives_dir: Path,
) -> str:
    lines: list[str] = []
    lines.append(
        "error: agent-requests archive coverage is incomplete for the "
        "Multi-Version-Agent-Compatibility rolling window."
    )
    lines.append("")
    lines.append(f"Archives root: {archives_dir}")
    lines.append("Missing archives (source: toolchain-versions.env + agent-versions.nix):")
    for tool_slug, version, expected_path in missing:
        try:
            rel = expected_path.relative_to(REPO_ROOT)
        except ValueError:
            rel = expected_path
        lines.append(f"  - {tool_slug} {version}: expected {rel}")
    lines.append("")
    lines.append("Record each missing archive via one of:")
    seen: set[tuple[str, str]] = set()
    for tool_slug, version, _ in missing:
        pair = (tool_slug, version)
        if pair in seen:
            continue
        seen.add(pair)
        lines.append(f"    just record-agent-archive {tool_slug} {version}")
    lines.append("")
    lines.append(
        "Or drop the version from DIY_{CLAUDE_CODE,CODEX}_VERSIONS "
        "in scripts/windows-devenv/toolchain-versions.env and from "
        "nix/agent-versions.nix if it is no longer in the rolling window."
    )
    return "\n".join(lines)


def parse_args(argv: Sequence[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description=(
            "Assert every claude-code / codex version listed in "
            "toolchain-versions.env + agent-versions.nix has a "
            "recorded agent-requests archive."
        ),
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
        "--archives-dir",
        type=Path,
        default=DEFAULT_ARCHIVES_DIR,
        help=f"Path to the agent-requests/ root (default: {DEFAULT_ARCHIVES_DIR}).",
    )
    return parser.parse_args(argv)


def main(argv: Sequence[str] | None = None) -> int:
    args = parse_args(argv if argv is not None else sys.argv[1:])

    # Log the explicit archive-coverage exemptions so the rationale is visible in
    # lint output (never a silent skip).
    for slug, reason in EXEMPT_TOOLS:
        print(f"exempt: {slug} — {reason}", file=sys.stderr)

    versions = collect_versions(args.env_file, args.nix_file)
    missing = missing_archives(versions, args.archives_dir)

    if missing:
        print(format_missing_report(missing, args.archives_dir), file=sys.stderr)
        return 1

    print("ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
