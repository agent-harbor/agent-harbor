#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
Multi-Version-Agent-Compatibility archive gate — CHANGE-POINT model.

The ``agent-requests/<agent>/<version>/tools.json`` corpus archives each
agent's LLM ``tools`` array. The corpus is a CHANGE-POINT corpus: an
archive is committed only at the versions where an agent's canonical tool
schema first CHANGES, keyed by the version where the new schema appears.
A version WITHOUT its own archive resolves to the change-point archive at
the latest archived version ``<=`` it (the schema in effect at that
version). This matches the record-arm resolver
``agent_archive_dir_for`` in
``tests/e2e-tests/acp-client-runs-scenario/tests/session_file_ahr_agreement.rs``.

The rolling two-month compatibility window (see the milestone file
``milestones/Multi-Version-Agent-Compatibility.milestones.org``)
enumerates each agent's in-window versions, in CHRONOLOGICAL order, in
``nix/agent-versions.nix``. That order is authoritative — it is NOT a
naive semver sort (amp's ``0.0.<epoch>-g<sha>`` and grok's calendar/opaque
tags break naive semver ordering), so this gate trusts the Nix list order.

This gate enforces three change-point invariants, computed from the Nix
window order plus the committed archives:

  a. RESOLVABILITY — every in-window version resolves to some archived
     version ``<=`` it. In particular the EARLIEST in-window version MUST
     have its own archive (the baseline anchor); otherwise the earliest
     versions cannot resolve. Any window version that cannot resolve is
     reported.

  b. NO REDUNDANCY — no two CONSECUTIVE committed in-window archives (in
     window order) have identical canonical (key-sorted) ``tools.json``.
     A redundant archive is a committed "change point" that did not
     actually change the schema, and is reported with the offending pair.

  c. NO JUNK — every directory under ``agent-requests/<agent>/`` is either
     a real in-window version for a known agent slug, or an entry on the
     documented ALLOWLIST of intentional non-window capability-evidence
     fixtures. Out-of-window / unknown-agent / mis-named directories
     (e.g. ``unknown``, ``test``, ``8.14.1`` under codex, stray
     ``claude/`` or ``gemini-cli/`` slugs) are reported.

The record arm (``session_file_ahr_agreement.rs``) and the resume arm
(``resume_from_ahr_matrix.rs``) both consume the SAME per-version fixture
shape (a single ``tools.json``, resolved to its change point), so this one
gate covers both.

On success the script prints ``ok`` and exits 0; on failure it prints one
line per violation with an actionable hint and exits 1.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path
from typing import Sequence

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_ENV_FILE = REPO_ROOT / "scripts" / "windows-devenv" / "toolchain-versions.env"
DEFAULT_NIX_FILE = REPO_ROOT / "nix" / "agent-versions.nix"
DEFAULT_ARCHIVES_DIR = REPO_ROOT / "agent-requests"

# Maps (env_key, nix_attr, agent-requests slug). The env key names (shell-style
# ALL_CAPS) and nix attribute names (kebab-case) differ by design.
TOOLS: Sequence[tuple[str, str, str]] = (
    ("DIY_CLAUDE_CODE_VERSIONS", "claude-code", "claude-code"),
    ("DIY_CODEX_VERSIONS", "codex", "codex"),
    ("DIY_OPENCODE_VERSIONS", "opencode", "opencode"),
    ("DIY_GOOSE_VERSIONS", "goose", "goose"),
    ("DIY_GEMINI_VERSIONS", "gemini", "gemini"),
    ("DIY_QWEN_VERSIONS", "qwen", "qwen"),
    ("DIY_COPILOT_VERSIONS", "copilot", "copilot"),
    ("DIY_AMP_VERSIONS", "amp", "amp"),
    ("DIY_GROK_VERSIONS", "grok", "grok"),
)

# Known gated slugs (for the NO-JUNK unknown-slug check).
KNOWN_SLUGS = {slug for _, _, slug in TOOLS}

# Documented ALLOWLIST of intentional NON-WINDOW fixtures kept as capability
# evidence (consumed by the version-aware question-capability registry tests in
# crates/ah-scenario-format + crates/llm-api-proxy). Each entry is referenced by
# its exact version string in those tests / the registry
# (crates/ah-scenario-format/src/agent_question/capabilities.rs), so it is an
# EXPLICIT, auditable exception to the in-window NO-JUNK rule — never a silent
# skip. These directories are exempt from the resolvability / redundancy checks
# (they are not part of any agent's rolling window).
ALLOWLIST: dict[str, set[str]] = {
    # ACP adapter build of Claude Code: the older -acp build does NOT surface
    # AskUserQuestion — evidence for capabilities.rs + capability_registry_fixtures.rs.
    "claude-code": {"v0.16.1-acp"},
    # ACP adapter builds of Codex — request_user_input present across -acp builds.
    # Referenced by capability_registry_fixtures.rs / capability_model_cm1.rs /
    # request_user_input_genuine_question_e2e.rs.
    "codex": {"v0.9.2-acp", "v0.11.1-acp"},
    # OpenCode `question` tool: present in 1.2.27 and 8.14.1, DROPPED in 1.14.35.
    # Historical capability evidence (capabilities.rs VersionScope + tests).
    "opencode": {"1.2.27", "1.14.35", "8.14.1"},
    # Qwen 0.14.5 declares a Claude-shaped `ask_user_question` tool — the
    # capability evidence referenced by the registry survey + agent_types.rs.
    "qwen": {"0.14.5"},
}

# ALLOWLISTED stray-slug directories. `agent-requests/gemini-cli/0.40.1` is the
# Gemini `ask_user` capability fixture: QuestionAgent::Gemini.fixture_key()
# returns "gemini-cli" (NOT "gemini"), so the capability survey in
# capability_registry_fixtures.rs reads it from this exact slug. The rolling
# window itself lives under the `gemini` slug. Kept + allowlisted here so the
# NO-JUNK check does not flag the (deliberately) mis-named survey fixture.
ALLOWLIST_SLUGS: dict[str, set[str]] = {
    "gemini-cli": {"0.40.1"},
    # Muse Code 1.4.8: the offline capture of the real binary's provider
    # request (tools.json + request.json + the minimal models.json catalog the
    # binary accepts) from milestones/Muse-Build-Integration.milestones.org M1.
    # Muse has no rolling window in nix/agent-versions.nix until that
    # campaign's M12; M12 moves `muse` into TOOLS and drops this entry.
    "muse": {"1.4.8"},
    # ZCode 0.18.0 (tag v4.0.0): the capture of the real CLI's first
    # /v1/messages request that the scenario tool profile's ZCODE_TOOLS is
    # pinned to (milestones/2026-11-23-Zai-ZCode-Integration.milestones.org
    # M6). ZCode has no rolling window in nix/agent-versions.nix until that
    # campaign's M21; M21 moves `zcode` into TOOLS and drops this entry.
    "zcode": {"0.18.0"},
    # MiniMax Code 0.7.6: the tools of the real CLI's first /v1/messages
    # request in an ACP session (`ask_user` included; a headless `exec` turn
    # omits it), the capability evidence for QuestionAgent::MinimaxCode
    # (milestones/2026-11-23-MiniMax-Code-Integration.milestones.org M12).
    # MiniMax Code has no rolling window in nix/agent-versions.nix until that
    # campaign's M21; M21 moves `minimax-code` into TOOLS and drops this entry.
    "minimax-code": {"0.7.6"},
}

# Agents intentionally EXEMPT from the archive gate entirely, with rationale.
# cursor (Cursor CLI / cursor-agent) speaks its OWN Connect/protobuf wire and
# carries its tool schema CLIENT-SIDE — it never emits an OpenAI/Anthropic-shaped
# `tools` request, so no request archive can be produced the way amp/copilot/codex
# do. Its per-version agreement is asserted on the ScenarioExpectation basis
# (session_file_agreement_cursor), which pins agent_archive_dir: None.
EXEMPT_TOOLS: Sequence[tuple[str, str]] = (
    (
        "cursor",
        "client-side tool schema; no wire-logged OpenAI/Anthropic tools request. "
        "Agreement asserted via ScenarioExpectation + proxy→AHR broadcast "
        "(session_file_agreement_cursor), not a request archive.",
    ),
)

_NIX_LIST_RE = re.compile(
    r"^\s*(?P<key>[a-zA-Z_][a-zA-Z0-9_-]*)\s*=\s*\[(?P<body>.*?)\]\s*;",
    re.MULTILINE | re.DOTALL,
)


def parse_env_versions(env_path: Path, key: str) -> list[str]:
    """Extract the comma-separated list assigned to ``key`` in a shell env file."""
    prefix = f"{key}="
    if not env_path.is_file():
        return []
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
    """Extract the ORDERED list of version strings assigned to ``key`` in the
    Nix attrset. The list order is chronological and authoritative."""
    text = nix_path.read_text(encoding="utf-8")
    for match in _NIX_LIST_RE.finditer(text):
        if match.group("key") != key:
            continue
        return re.findall(r'"([^"]+)"', match.group("body"))
    return []


def canonical_tools(tools_json: Path) -> str:
    """The committed tools.json content, used to compare consecutive archives.

    Canonicalisation is SINGLE-SOURCED in Rust
    (``llm_api_proxy::scenario::canonical_tool_definitions``): every committed
    ``tools.json`` is written by the one corpus-refresh tool
    (``capture-agent-request-fixtures``), so the on-disk bytes are ALREADY the
    canonical form (sorted keys, ``cache_control`` stripped, tools sorted by
    canonical capability name). This gate therefore compares the raw file
    content byte-wise instead of re-canonicalising with a second (weaker)
    key-sort here — two byte-identical archives are redundant change points.
    Run ``capture-agent-request-fixtures canonicalize <file>`` for the Rust
    canonical form out-of-band."""
    return tools_json.read_text(encoding="utf-8")


def archived_versions(agent_dir: Path) -> set[str]:
    """The set of version directories present under an agent's archive dir."""
    if not agent_dir.is_dir():
        return set()
    return {p.name for p in agent_dir.iterdir() if p.is_dir()}


def check_agent(
    slug: str,
    window: list[str],
    env_versions: list[str],
    agent_dir: Path,
) -> list[str]:
    """Return the list of violation lines for one gated agent (empty = ok)."""
    problems: list[str] = []
    allow = ALLOWLIST.get(slug, set())
    present = archived_versions(agent_dir)

    def has_archive(version: str) -> bool:
        return (agent_dir / version / "tools.json").is_file()

    # In-window versions that have their own committed archive, in window order.
    committed_window = [v for v in window if has_archive(v)]

    # --- (a) RESOLVABILITY -------------------------------------------------
    # Every in-window version (Nix window ∪ env-file window) must resolve to an
    # archived window version at or before it. Walk window order tracking the
    # most recent archived version; any version seen before the first archive is
    # unresolvable (the baseline anchor is missing).
    resolvable: dict[str, str | None] = {}
    latest_archive: str | None = None
    for version in window:
        if has_archive(version):
            latest_archive = version
        resolvable[version] = latest_archive

    check_versions = list(dict.fromkeys(window + env_versions))
    for version in check_versions:
        resolved = resolvable.get(version)
        if version not in window:
            # An env-file version outside the Nix window: resolvable only if it
            # matches a window version exactly (handled above) — otherwise flag.
            problems.append(
                f"{slug} {version}: listed in the Windows DIY env file but absent "
                f"from the Nix window order (nix/agent-versions.nix); cannot resolve."
            )
            continue
        if resolved is None:
            problems.append(
                f"{slug} {version}: no archived change-point at or before this "
                f"in-window version (the earliest in-window version must have its "
                f"own agent-requests/{slug}/<version>/tools.json baseline anchor). "
                f"Record it with:  just record-agent-archive {slug} {window[0]}"
            )

    # --- (b) NO REDUNDANCY -------------------------------------------------
    prev_version: str | None = None
    prev_canon: str | None = None
    for version in committed_window:
        cur_canon = canonical_tools(agent_dir / version / "tools.json")
        if prev_canon is not None and cur_canon == prev_canon:
            problems.append(
                f"{slug} {version}: redundant archive — its canonical tools.json is "
                f"IDENTICAL to the previous committed change-point {prev_version}. "
                f"A change-point archive must actually change the schema. Remove "
                f"agent-requests/{slug}/{version}/ (it resolves to {prev_version})."
            )
        prev_version, prev_canon = version, cur_canon

    # --- (c) NO JUNK -------------------------------------------------------
    window_set = set(window)
    for version in sorted(present):
        if version in window_set or version in allow:
            continue
        problems.append(
            f"{slug} {version}: junk archive directory — not an in-window version "
            f"(nix/agent-versions.nix) and not on the documented ALLOWLIST. "
            f"Remove agent-requests/{slug}/{version}/, or add it to the ALLOWLIST "
            f"in scripts/check-agent-archive-coverage.py if it is an intentional "
            f"non-window capability fixture."
        )

    return problems


def check_stray_slugs(archives_dir: Path, problems: list[str]) -> None:
    """Flag whole directories under agent-requests/ whose slug is neither a known
    gated agent, the exempt cursor agent, nor an allowlisted stray survey slug."""
    if not archives_dir.is_dir():
        return
    exempt_slugs = {slug for slug, _ in EXEMPT_TOOLS}
    for entry in sorted(archives_dir.iterdir()):
        if not entry.is_dir():
            continue
        slug = entry.name
        if slug in KNOWN_SLUGS or slug in exempt_slugs:
            continue
        allow = ALLOWLIST_SLUGS.get(slug)
        if allow is None:
            problems.append(
                f"{slug}/: unknown agent slug — not a known gated agent, not the "
                f"exempt cursor agent, and not an allowlisted survey slug. Remove "
                f"agent-requests/{slug}/ (real agent slugs: {sorted(KNOWN_SLUGS)})."
            )
            continue
        for version in sorted(archived_versions(entry)):
            if version not in allow:
                problems.append(
                    f"{slug} {version}: junk directory under an allowlisted stray "
                    f"survey slug. Allowlisted for {slug}: {sorted(allow)}. "
                    f"Remove agent-requests/{slug}/{version}/."
                )


def parse_args(argv: Sequence[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description=(
            "Assert the agent-requests change-point corpus is resolvable, "
            "non-redundant, and free of junk directories."
        ),
    )
    parser.add_argument("--env-file", type=Path, default=DEFAULT_ENV_FILE)
    parser.add_argument("--nix-file", type=Path, default=DEFAULT_NIX_FILE)
    parser.add_argument("--archives-dir", type=Path, default=DEFAULT_ARCHIVES_DIR)
    return parser.parse_args(argv)


def main(argv: Sequence[str] | None = None) -> int:
    args = parse_args(argv if argv is not None else sys.argv[1:])

    for slug, reason in EXEMPT_TOOLS:
        print(f"exempt: {slug} — {reason}", file=sys.stderr)

    problems: list[str] = []
    for env_key, nix_attr, slug in TOOLS:
        window = parse_nix_versions(args.nix_file, nix_attr)
        env_versions = parse_env_versions(args.env_file, env_key)
        if not window:
            problems.append(
                f"{slug}: no version window found in {args.nix_file} (attr {nix_attr})."
            )
            continue
        problems.extend(
            check_agent(slug, window, env_versions, args.archives_dir / slug)
        )

    check_stray_slugs(args.archives_dir, problems)

    if problems:
        print(
            "error: agent-requests change-point corpus violates the "
            "Multi-Version-Agent-Compatibility invariants:",
            file=sys.stderr,
        )
        print("", file=sys.stderr)
        print(f"Archives root: {args.archives_dir}", file=sys.stderr)
        for line in problems:
            print(f"  - {line}", file=sys.stderr)
        return 1

    print("ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
