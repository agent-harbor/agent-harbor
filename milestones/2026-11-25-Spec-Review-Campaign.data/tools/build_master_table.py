#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:disable
"""Build the spec-review campaign master cluster table (milestone M1).

Reads the five raw clustering passes in ``../clusters/*.json``, re-resolves
every listed path against the authoritative checkouts (decision D3 in
``../decisions.md``), merges and de-duplicates the clusters, verifies each
file, tags tier / wave / persona / baseline, and writes ``../master-table.json``
and ``../master-table.md``.

Run with the stdlib only, isolated from the current directory::

    python3 -I milestones/2026-11-25-Spec-Review-Campaign.data/tools/build_master_table.py

Re-run it whenever a checkout moves; the output records the commit of every
checkout it read (``repo_head``), so a changed table is a changed input. The
script is also a library: ``build()`` returns the table without touching
disk, ``write()`` renders both files.

Token counts are ``bytes / 4`` over the files that exist. That is an
estimate; the real tokenizer arrives with the packer in milestone M2.

Raw-pass path conventions this script understands:

* plain relative path: relative to the cluster's repo (first ``+`` part);
* ``<repo>:<path>``: a file of another repo of a multi-repo cluster;
* ``../<repo>/<path>``: a sibling repo (codetracer pass);
* ``<repo>/<path>`` where ``<repo>`` is a known checkout name (blocksense and
  infra passes);
* absolute path (the "remaining" pass): used as written.
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
from collections import Counter, defaultdict
from pathlib import Path

HERE = Path(__file__).resolve().parent
DATA = HERE.parent
CLUSTERS = DATA / "clusters"
HOME = Path(os.environ.get("CAMPAIGN_HOME", str(Path.home())))

# --------------------------------------------------------------------------
# Authoritative checkouts (decision D3). A repo name used in a raw pass maps
# to exactly one root; the root is recorded per cluster as source_checkout.
# --------------------------------------------------------------------------
M = HOME / "m" / "dev"
AH = HOME / "ah" / "dev"
REPO_ROOTS: dict[str, Path] = {
    "reprobuild-specs": M / "reprobuild-specs",
    "reprobuild": M / "reprobuild",
    "runquota": M / "runquota",
    "nixos-modules": M / "nixos-modules",
    "metacraft-specs": M / "metacraft-specs",
    "vivafolio-specs": M / "vivafolio-specs",
    "turing-db-specs": M / "turing-db-specs",
    "grip-specs": M / "grip-specs",
    "ing3-specs": M / "ing3-specs",
    "codetracer-specs": M / "codetracer-specs",
    "codetracer-trace-format-spec": M / "codetracer-trace-format-spec",
    "codetracer-native-backend": M / "codetracer-native-backend",
    # agent-harbor specs; platform specs are its submodule platform/specs.
    "agent-harbor": AH / "agent-harbor",
    "agent-harbor/platform": AH / "agent-harbor",
    "metacraft-dev-guidelines": AH / "metacraft-dev-guidelines",
    "ah-infra": AH / "infra",
    "ah-vm-image-templates": AH / "ah-vm-image-templates",
    "metacraft-infra": M / "infra",
    # No checkout in ~/m/dev: the blocksense workspace.
    "blocksense-specs": HOME / "blocksense" / "blocksense-specs",
    "BlocksenseOS": HOME / "blocksense" / "BlocksenseOS",
    "block-explorer": HOME / "blocksense" / "block-explorer",
    "blocksense-oracle-runtime": HOME / "blocksense" / "blocksense-oracle-runtime",
}
# Prefix tokens that may start a path in the blocksense/infra pass.
PATH_PREFIX_REPOS = [
    "blocksense-specs", "blocksense-oracle-runtime", "BlocksenseOS",
    "block-explorer", "ah-infra", "ah-vm-image-templates", "metacraft-infra",
    "metacraft-dev-guidelines",
]


def git_head(root: Path) -> str | None:
    try:
        out = subprocess.run(
            ["git", "-C", str(root), "rev-parse", "HEAD"],
            capture_output=True, text=True, check=True, timeout=30)
        return out.stdout.strip()
    except (subprocess.SubprocessError, OSError):
        return None


_toplevel_cache: dict[str, Path | None] = {}


def git_toplevel(path: Path) -> Path | None:
    """Nearest enclosing directory holding a ``.git`` entry (file or dir).

    A submodule's ``.git`` is a file, so ``agent-harbor/platform/specs``
    resolves to the platform submodule, not to agent-harbor.
    """
    d = path if path.is_dir() else path.parent
    key = str(d)
    if key in _toplevel_cache:
        return _toplevel_cache[key]
    cur, found = d, None
    while True:
        if (cur / ".git").exists():
            found = cur
            break
        if cur.parent == cur:
            break
        cur = cur.parent
    _toplevel_cache[key] = found
    return found


_head_cache: dict[str, str | None] = {}


def head_of(root: Path) -> str | None:
    key = str(root)
    if key not in _head_cache:
        _head_cache[key] = git_head(root)
    return _head_cache[key]


def tilde(p: Path | str) -> str:
    s = str(p)
    h = str(HOME)
    return "~" + s[len(h):] if s == h or s.startswith(h + "/") else s


def split_repo_field(repo: str) -> list[str]:
    """Names of the repos of a cluster, from the free-text ``repo`` field."""
    main = re.split(r"\s*[(]", repo)[0]
    parts = [p.strip() for p in re.split(r"\s*\+\s*", main) if p.strip()]
    return parts


def resolve_path(raw: str, repos: list[str]) -> tuple[Path | None, str | None]:
    """Map a raw-pass path to (absolute path, repo name). No existence check."""
    if raw.startswith("/"):
        return Path(raw), None
    m = re.match(r"^([A-Za-z0-9_.-]+):(.*)$", raw)
    if m and m.group(1) in REPO_ROOTS:
        return REPO_ROOTS[m.group(1)] / m.group(2), m.group(1)
    if raw.startswith("../"):
        name, _, rest = raw[3:].partition("/")
        if name in REPO_ROOTS:
            return REPO_ROOTS[name] / rest, name
        return None, None
    first = raw.split("/", 1)[0]
    if first in PATH_PREFIX_REPOS and first in REPO_ROOTS and "/" in raw:
        return REPO_ROOTS[first] / raw.split("/", 1)[1], first
    # Unprefixed: first repo of the cluster that holds the file, else the first.
    candidates = [r for r in repos if r in REPO_ROOTS]
    for r in candidates:
        if (REPO_ROOTS[r] / raw).exists():
            return REPO_ROOTS[r] / raw, r
    if candidates:
        return REPO_ROOTS[candidates[0]] / raw, candidates[0]
    return None, None


# --------------------------------------------------------------------------
# Tracked-file index: used for move detection and the coverage section.
# --------------------------------------------------------------------------
_index_cache: dict[str, list[str]] = {}


def tracked_files(root: Path) -> list[str]:
    """Paths (relative to ``root``) tracked by git in the checkout at ``root``."""
    key = str(root)
    if key not in _index_cache:
        try:
            out = subprocess.run(
                ["git", "-C", str(root), "ls-files", "-z"],
                capture_output=True, text=True, check=True, timeout=120)
            _index_cache[key] = [p for p in out.stdout.split("\0") if p]
        except (subprocess.SubprocessError, OSError):
            _index_cache[key] = []
    return _index_cache[key]


def find_moved(root: Path, rel: str) -> tuple[str | None, list[str]]:
    """Locate a file that vanished from ``rel`` by basename.

    Returns (unique_new_path, candidates). The unique answer is chosen only
    when exactly one tracked file has the basename, or exactly one shares the
    longest trailing path suffix with the old path; otherwise the candidates
    are returned for a human to resolve.
    """
    base = rel.rsplit("/", 1)[-1]
    cands = [p for p in tracked_files(root) if p.rsplit("/", 1)[-1] == base
             and not p.startswith(".git-worktrees/")]
    if len(cands) == 1:
        return cands[0], cands
    if not cands:
        return None, []
    want = rel.split("/")

    def suffix_len(p: str) -> int:
        have = p.split("/")
        n = 0
        while n < min(len(want), len(have)) and want[-1 - n] == have[-1 - n]:
            n += 1
        return n
    best = max(suffix_len(p) for p in cands)
    top = [p for p in cands if suffix_len(p) == best]
    if len(top) == 1 and best >= 2:
        return top[0], cands
    return None, cands


# --------------------------------------------------------------------------
# Loading and resolving the raw passes.
# --------------------------------------------------------------------------
PASS_FILES = [
    ("agent-harbor", "clusters-agent-harbor.json"),
    ("blocksense-infra", "clusters-blocksense-infra.json"),
    ("codetracer", "clusters-codetracer.json"),
    ("metacraft", "clusters-metacraft.json"),
    ("remaining", "clusters-remaining.json"),
]
DERIVED_RE = re.compile(r"#.*$")


def checkout_meta(root: Path) -> dict:
    """Branch, HEAD, upstream lag and dirty-file set of one checkout."""
    def run(*args: str, strip: bool = True) -> str:
        try:
            out = subprocess.run(["git", "-C", str(root), *args], capture_output=True,
                                 text=True, timeout=120).stdout
            return out.strip() if strip else out
        except (subprocess.SubprocessError, OSError):
            return ""
    status = run("status", "--porcelain=v1", "-z", "--untracked-files=no", strip=False)
    dirty = sorted({e[3:] for e in status.split("\0") if len(e) > 3})
    behind = run("rev-list", "--count", "HEAD..@{u}")
    return {
        "head": head_of(root),
        "branch": run("branch", "--show-current") or "(detached)",
        "behind_upstream": int(behind) if behind.isdigit() else None,
        "dirty_files": dirty,
    }


class Resolver:
    """Resolves raw-pass paths and caches per-checkout metadata."""

    def __init__(self) -> None:
        self.checkouts: dict[str, dict] = {}

    def checkout_for(self, path: Path) -> str | None:
        top = git_toplevel(path)
        if top is None:
            return None
        key = tilde(top)
        if key not in self.checkouts:
            meta = checkout_meta(top)
            meta["root"] = key
            self.checkouts[key] = meta
        return key

    def resolve_one(self, raw: str, repos: list[str]) -> dict:
        """One file record: checkout, path (repo-relative), status flags."""
        derived = None
        if "#" in raw:
            derived = raw[raw.index("#") + 1:]
            raw = DERIVED_RE.sub("", raw)
        raw = raw.strip()
        ap, repo = resolve_path(raw, repos)
        rec: dict = {"raw": raw, "exists": False}
        if derived:
            rec["derived"] = derived
        if ap is None:
            rec["why_missing"] = "unresolvable repo prefix"
            return rec
        if not ap.exists():
            top = git_toplevel(ap.parent if ap.parent.exists() else REPO_ROOTS.get(repo or "", ap.parent))
            root = REPO_ROOTS.get(repo or "")
            if root is None:
                # absolute raw path: use the nearest existing checkout
                cur = ap.parent
                while not cur.exists() and cur != cur.parent:
                    cur = cur.parent
                root = git_toplevel(cur)
            if root is not None and root.exists():
                top = git_toplevel(root)
                rel = str(ap.relative_to(root)) if ap.is_relative_to(root) else None
                if rel and top is not None:
                    new, cands = find_moved(top, str(Path(root, rel).relative_to(top)))
                    if new:
                        ap = top / new
                        rec["moved_from"] = raw
                    else:
                        rec["why_missing"] = ("not found; basename candidates: " + ", ".join(cands[:4])
                                              if cands else "not found in checkout")
                        rec["checkout"] = self.checkout_for(top)
                        rec["path"] = str(Path(root, rel).relative_to(top))
                        return rec
                else:
                    rec["why_missing"] = "checkout root missing"
                    return rec
            else:
                rec["why_missing"] = "no checkout at " + tilde(ap.parent)
                return rec
        key = self.checkout_for(ap)
        rec["exists"] = True
        rec["checkout"] = key
        top = git_toplevel(ap)
        rec["path"] = str(ap.relative_to(top)) if top else str(ap)
        rec["bytes"] = ap.stat().st_size
        rec["abs"] = str(ap)
        return rec


def load_passes() -> list[dict]:
    out: list[dict] = []
    for pass_name, fname in PASS_FILES:
        for c in json.loads((CLUSTERS / fname).read_text()):
            c = dict(c)
            c["pass"] = pass_name
            out.append(c)
    return out


# --------------------------------------------------------------------------
# Editorial decisions. Everything a human decided is in this section, with
# its reason, so a regeneration never silently changes a judgement.
# --------------------------------------------------------------------------
SURVEY_DATE = "2026-11-25"
MIN_TOK, MAX_TOK = 30_000, 150_000
SPLIT_TARGET = 110_000
MAINLINE_BRANCHES = {"dev", "latest", "live", "main", "agents", "spec"}

# Clusters dropped from the table. superseded_by is verified at build time:
# the share of the dropped cluster's files that the superseders cover is
# recorded next to the reason.
DROPS: dict[str, dict] = {
    "back-office-database": {
        "reason": "umbrella cluster of 874K tokens whose own note says to use the `bod-*` sub-clusters "
                  "for fresh rounds; the `bod-*` clusters, partner-program, customer-identity-sso and "
                  "metacraft-api-gateway carry its files",
        "superseded_by": ["bod-core-design", "bod-schema", "bod-partner-finance",
                          "bod-privacy-reliability-integration", "bod-implementation-plan",
                          "partner-program", "customer-identity-sso", "metacraft-api-gateway"],
    },
    "native-backend-repo-docs": {
        "reason": "file set is a subset of native-backend-replay-design (same repo, newer pass)",
        "superseded_by": ["native-backend-replay-design"],
    },
}
# The codetracer pass drew these from codetracer-specs/Front-Ends/IsoNim/,
# which no longer exists there; the IsoNim specifications moved to isonim-pm.
for _n, _sup in {
    "isonim-core-framework": ["isonim-core-framework-and-renderers"],
    "isonim-editor-spec": ["isonim-editor"],
    "isonim-editor-status": [],
    "isonim-render-stream": ["isonim-core-framework-and-renderers"],
    "isonim-tui": ["isonim-core-framework-and-renderers"],
    "isonim-platform-hosting": ["isonim-platform-control-plane"],
    "isonim-design-review-database": ["isonim-forum-data-and-threat-model"],
}.items():
    DROPS[_n] = {
        "reason": "codetracer-specs/Front-Ends/IsoNim/ no longer exists: the IsoNim specifications "
                  "moved to isonim-pm; its clusters (remaining pass) replace this one"
                  + ("" if _sup else " (the status ledger has no successor and is a ledger anyway)"),
        "superseded_by": _sup,
        "only_if_pass": "codetracer",
    }
DROP_REPO = {
    "ing3-specs": "ing3-specs is a stale linked worktree of codetracer-specs (branch "
                  "ing3-refusal-semantics, September 2026 layout); the codetracer-specs partition "
                  "covers the same documents at their current paths",
}

# Clusters that are not specifications although their files are not
# status ledgers by name.
FORCED_SKIP = {
    "rb-commercialization-scratch-research": "scratch research notes for commercialisation, not a specification",
    "ah-security-review-reports": "outputs of earlier security reviews, not specifications; a review of a review adds nothing until the specs they reviewed are converged",
    "vivafolio-marketing": "marketing copy, not a specification",
}

CRED_SESSIONS = {
    "account-selection-policy", "agent-fault-injection-and-credential-switching",
    "chat-history-encrypted-store", "credential-sync-and-minting", "credential-vault-core",
    "login-capture-and-browser-automation", "remote-llm-proxy", "sensitive-data-protection",
    "session-core", "session-import-search-archive", "usage-limits-and-telemetry",
    "llm-request-capture-active-proxy", "agent-supervision-anti-halting",
    "communication-channels", "durability-ha", "workspaces-and-execution-profiles",
    "long-horizon-and-task-orchestration", "workflow-graphs-and-triggers",
}
WAVES = [
    "agent-harbor platform", "agent-harbor credentials/sessions", "agent-harbor infra+UI",
    "reprobuild", "runquota+io-mon", "codetracer trace-format", "codetracer MCR",
    "codetracer other", "metacraft-specs back-office", "metacraft-specs other", "grip",
    "vivafolio", "gosti+tools", "blocksense", "infra", "policies", "isonim",
]
# Waves that make up the first review wave (tier B); the rest are tier C.
# A proposal for the operator: the choice follows existing baselines and the
# age of the specs, not any technical constraint.
FIRST_WAVES = {
    "agent-harbor platform", "agent-harbor credentials/sessions", "reprobuild",
    "runquota+io-mon", "codetracer trace-format", "metacraft-specs back-office", "policies",
}
PILOTS = {
    "rb-store-and-local-caching": "reprobuild: a single-repo cluster with a whole-repo baseline "
        "bundle and neighbours (rb-distributed-cache-and-peer-cache) that exercise the seam test",
    "runquota-observation-store": "runquota: the smallest viable cluster, crosses two repos "
        "(reprobuild-specs plus runquota) and so tests per-file revision recording",
    "bod-partner-finance": "metacraft-specs: nine files (a real attachment-count test), the "
        "top of the reviewable range (oversize-risk probe), a strong repeated-campaign baseline and a "
        "deliberate seam to partner-program. Alternative if a smaller or two-file shape is wanted: "
        "bod-core-design (five files, 144K). Not bod-implementation-plan: a single 221K ledger",
}

BASELINE_DIR = HOME / "Documents" / "repomix"
BASELINE_BY_NAME: list[tuple[str, dict]] = [
    (r"^(platform-|review-methodology-and-primers$)",
     {"kind": "past-campaign", "strength": "repeated",
      "ref": "platform/specs/Review-Methodology.md (focused topic bundles, fan-out plus integration passes)",
      "check": "ah:platform/specs/Review-Methodology.md"}),
    (r"^bod-|^cross-product-tenancy-and-shared-database$",
     {"kind": "past-campaign", "strength": "repeated",
      "ref": "~/Documents/repomix/Metacraft-Back-Office-Database-Review.md (run repeatedly)",
      "check": "Metacraft-Back-Office-Database-Review.md"}),
    (r"^partner-program$",
     {"kind": "past-campaign", "strength": "single",
      "ref": "~/Documents/repomix/Metacraft-Partner-Program.md",
      "check": "Metacraft-Partner-Program.md"}),
    (r"^mcr-core-architecture$",
     {"kind": "whole-bundle", "strength": "single",
      "ref": "~/Documents/repomix/Multi-Core-Recorder.md (repomix-mcr, 2026-06-26)",
      "check": "Multi-Core-Recorder.md"}),
    (r"^grip-stdlib-",
     {"kind": "whole-bundle", "strength": "single",
      "ref": "~/Documents/repomix/GRIP-Stdlib-Research.md (2026-06-26)",
      "check": "GRIP-Stdlib-Research.md"}),
    (r"^blocktracer-",
     {"kind": "whole-bundle", "strength": "single",
      "ref": "~/Documents/repomix/BlockTracer-Review.md (2026-08-24)",
      "check": "BlockTracer-Review.md"}),
    (r"^nixos-modules-terraform-and-workspace-admin$",
     {"kind": "whole-bundle", "strength": "single",
      "ref": "~/Documents/repomix/Terraform-Shared-Infrastructure.md (2026-06-26)",
      "check": "Terraform-Shared-Infrastructure.md"}),
]
BASELINE_BY_REPO: list[tuple[str, dict]] = [
    ("reprobuild-specs", {"kind": "whole-bundle", "strength": "single",
                          "ref": "~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, whole repo, unfocused)",
                          "check": "Reprobuild-Specs.md"}),
    ("grip-specs", {"kind": "whole-bundle", "strength": "single",
                    "ref": "~/Documents/repomix/GRIP-Specs.md (2026-06-26, whole repo)",
                    "check": "GRIP-Specs.md"}),
]

# Expected-but-absent facts the passes reported, kept as defect entries.
KNOWN_DEFECTS = [
    {"title": "ah-mon has no specification anywhere (decision D7)",
     "where": "campaign scope list; `~/m/dev/repos/*.toml`, `~/m/dev`, `~/m/manager`, agent-harbor",
     "what": "a case-insensitive search for ah-mon, ah_mon and AH-Mon over md, org, toml, nim, rs and nix files found only `AH_MONITORING*` environment variables and agent-monitor issue titles. The monitoring specifications that do exist are io-mon (cluster io-mon-and-stackable-hooks) and the agent-harbor specs AHR-Event-Fusion, ah-agent-record, Command-Execution-Tracing, LLM-Request-Capture and Agent-Session-Supervision",
     "expected": "every repo named in the scope has a checkout and specs",
     "category": "spec-gap", "agnostic": "no",
     "follow": "operator answers D7; the table clusters io-mon and the agent-harbor monitoring specs until then",
     "evidence": "clusters/clusters-remaining.md, first section"},
    {"title": "agent-harbor-public/ah-lib is a published mirror that differs from ah-lib/",
     "where": "agent-harbor `agent-harbor-public/ah-lib/` versus `ah-lib/`",
     "what": "two copies of the guides and workflows with different content; only `ah-lib/` is clustered",
     "expected": "a published mirror is byte-identical to its source or regenerated by a named step",
     "category": "environment", "agnostic": "yes",
     "follow": "none yet", "evidence": "clusters/clusters-remaining.md, agent-harbor subtrees"},
    {"title": "codetracer/docs/book/src duplicates docs/book-isonim/content",
     "where": "codetracer product repo", "what": "an old mdBook copy next to its replacement; neither is clustered beyond the DAP and testing docs",
     "expected": "one authoritative copy", "category": "spec-gap", "agnostic": "yes",
     "follow": "none yet", "evidence": "clusters/clusters-remaining.md"},
    {"title": "vivafolio-docs is an older pre-rename copy of vivafolio-specs",
     "where": "`~/metacraft/vivafolio-docs` (59 files)",
     "what": "identical to vivafolio-specs except three older documents and a missing GRIP document; skipped as a stale duplicate, and outside the authoritative checkouts of D3",
     "expected": "a renamed repository leaves no live copy under the old name",
     "category": "environment", "agnostic": "yes", "follow": "none yet",
     "evidence": "clusters/clusters-metacraft-unclustered.json"},
    {"title": "The test-certificates, DemoVideoScript and GuiAssert specs are read from ~/m/manager",
     "where": "`~/m/manager/{test-certificates-spec,test-certificates-tools,DemoVideoScript-pm,GuiAssert-pm,TermAssert-pm,stackable-hooks-macos-tools,hypervisor-primitive-probes,website-design-system}`",
     "what": "no checkout in ~/m/dev; the manager workspace copy is on branch `manager` and may lag its remote (the pass could not tell)",
     "expected": "the same repo has one authoritative checkout",
     "category": "environment", "agnostic": "yes",
     "follow": "recorded per cluster as source_checkout; the operator confirms the copies are current before bundling",
     "evidence": "clusters/clusters-remaining.md"},
    {"title": "reproos and the reproos web site are read from sibling worktrees",
     "where": "`~/ah/voice-campaign/reproos` (branch voice-campaign), `~/m/reprobuild-website-work/reproos-web-site`",
     "what": "no reproos checkout in ~/m/dev; the first is a campaign worktree, so its documents may include unlanded work",
     "expected": "specs are read at a mainline revision",
     "category": "environment", "agnostic": "yes", "follow": "recorded as source_checkout and repo_head; the operator decides whether to bundle at a mainline commit instead",
     "evidence": "clusters/clusters-remaining.md"},
]


# --------------------------------------------------------------------------
# Tagging helpers (pure functions, unit-tested).
# --------------------------------------------------------------------------
LEDGER_PATH_RE = re.compile(
    r"(\.(status|milestones)\.(org|md)$)|(\.handoff\.)|((^|/)(milestones|issues)/)")


def is_ledger_path(path: str) -> bool:
    return bool(LEDGER_PATH_RE.search(path))


def ledger_fraction(files: list[dict]) -> float:
    """Share of the cluster's bytes held by status/milestone/issue files.

    Derived excerpts are ignored: they are a deliberate cut of an oversized
    file, chosen by the clustering pass for its content.
    """
    real = [f for f in files if f["exists"] and not f.get("derived")]
    total = sum(f["bytes"] for f in real)
    if not total:
        return 0.0
    return sum(f["bytes"] for f in real if is_ledger_path(f["path"])) / total


def persona_of(rationale: str) -> str:
    """The expert who could judge a cluster, from the pass's rationale text."""
    m = re.search(r"Persona:\s*([^.;]+)", rationale)
    if m:
        return m.group(1).strip()
    head = rationale.strip()
    if ":" in head[:110]:
        return head.split(":", 1)[0].strip()
    return re.split(r"(?<=[a-z)])\.\s", head, maxsplit=1)[0][:100].strip()


def assign_wave(name: str, repo: str, pass_name: str, files: list[str]) -> str:
    if pass_name == "agent-harbor" and repo.startswith("agent-harbor/platform"):
        return "agent-harbor platform"
    if name in CRED_SESSIONS:
        return "agent-harbor credentials/sessions"
    if repo.startswith("agent-harbor"):
        return "agent-harbor infra+UI"
    if name.startswith("runquota-") or name in {"io-mon-and-stackable-hooks",
                                                "nim-shm-shared-memory-libraries"}:
        return "runquota+io-mon"
    if name in {"ci-runner-fleet-and-binary-cache-deploy", "ci-runner-fleet-and-releases",
                "fleet-observability-and-cache-ops", "infra-governance-and-terraform"} \
            or name.startswith(("nixos-modules-", "ah-infra-", "metacraft-infra-")):
        return "infra"
    if name.startswith(("rb-", "reproos-", "reprobuild-")) or name == "vm-harness-and-multi-os-automation":
        return "reprobuild"
    if name.startswith(("ctfs-", "trace-filters-")) or name == "codetracer-recorders-ctfs-audits":
        return "codetracer trace-format"
    if name.startswith("mcr-") or name == "native-backend-and-ttd":
        return "codetracer MCR"
    if name.startswith("isonim-"):
        return "isonim"
    if pass_name == "codetracer" or repo.startswith(("codetracer", "aztec", "blocktracer")) \
            or name.startswith(("native-recorder-", "native-backend-", "blocktracer-", "aztec-")):
        return "codetracer other"
    if name.startswith("bod-") or name in {
            "partner-program", "cross-product-tenancy-and-shared-database",
            "customer-identity-sso"} or name.startswith("metacraft-api-"):
        return "metacraft-specs back-office"
    if repo.startswith(("metacraft-specs", "turing-db")):
        return "metacraft-specs other"
    if repo.startswith("grip"):
        return "grip"
    if repo.startswith("vivafolio"):
        return "vivafolio"
    if name in {"gosti-vm-harness-and-hypervisor-probes", "test-certificates-standard",
                "demovideoscript-and-assert-tooling", "website-design-system-and-sites"}:
        return "gosti+tools"
    if name.startswith("blocksense"):
        return "blocksense"
    if name.startswith("policies-"):
        return "policies"
    raise ValueError(f"no wave for cluster {name!r} (repo {repo!r})")


def skip_reason_of(name: str, files: list[dict], notes: str) -> str | None:
    """Reason a cluster is tier S, or None. Decision D2 default: skip ledgers.

    A cluster is skipped when nothing but ledgers remains (no specification
    file at all), or when its name declares it a ledger cluster and ledgers
    hold at least half of its bytes. A mixed cluster stays; its ledger files
    are excluded from the review size instead (``exclude_ledgers``).
    """
    if name in FORCED_SKIP:
        return FORCED_SKIP[name]
    frac = ledger_fraction(files)
    present = [f for f in files if f["exists"] and not f.get("derived")]
    named = bool(re.search(r"(-status|-ledgers|-milestones|milestones-|status-docs)", name))
    if present and (frac >= 0.999 or (named and frac >= 0.5)):
        kind = "issue records" if all("issues/" in f["path"] for f in present) \
            else "status and milestone ledgers"
        return f"{kind} ({round(frac * 100)}% of bytes), not specifications; decision D2 default (skip)"
    return None


def split_proposal(files: list[dict], name: str, target: int = SPLIT_TARGET) -> list[dict]:
    """Greedy split of an oversized cluster, keeping directories together."""
    items = [f for f in files if f["exists"]]
    items.sort(key=lambda f: (f["path"].rsplit("/", 1)[0] if "/" in f["path"] else "", f["path"]))
    parts: list[list[dict]] = [[]]
    size = 0
    for f in items:
        t = f["bytes"] // 4
        if parts[-1] and size + t > target:
            parts.append([])
            size = 0
        parts[-1].append(f)
        size += t
    out = []
    for i, p in enumerate(parts, 1):
        out.append({"suffix": f"part-{i}", "files": len(p),
                    "est_tokens": sum(f["bytes"] // 4 for f in p),
                    "paths": [f["path"] for f in p]})
    return out


def baseline_for(name: str, repo: str, notes: str) -> dict:
    for pat, base in BASELINE_BY_NAME:
        if re.search(pat, name):
            return dict(base)
    m = re.search(r"Documents/repomix/([A-Za-z0-9._-]+\.md)", notes)
    if m:
        return {"kind": "whole-bundle", "strength": "single",
                "ref": f"~/Documents/repomix/{m.group(1)}", "check": m.group(1)}
    for r, base in BASELINE_BY_REPO:
        if repo.startswith(r) and re.search(r"(?i)past campaign|baseline", notes):
            return dict(base)
    return {"kind": "none", "strength": "none", "ref": None, "check": None}


def verify_baseline(base: dict) -> dict:
    out = {k: v for k, v in base.items() if k != "check"}
    chk = base.get("check")
    if chk is None:
        out["exists"] = None
    elif chk.startswith("ah:"):
        out["exists"] = (REPO_ROOTS["agent-harbor"] / chk[3:]).exists()
    else:
        out["exists"] = (BASELINE_DIR / chk).exists()
    return out


def is_kebab(name: str) -> bool:
    return bool(re.fullmatch(r"[a-z0-9]+(-[a-z0-9]+)*", name))


def kebab(name: str) -> str:
    return re.sub(r"[^a-z0-9]+", "-", name.lower()).strip("-")


# --------------------------------------------------------------------------
# The build.
# --------------------------------------------------------------------------
GENERATED_RE = re.compile(r"(\.generated\.|visual-review-brief|(^|/)repomix/|-generated\.)")
SPEC_EXT = (".md", ".org")
NONSPEC_DIR_RE = re.compile(
    r"(^|/)(references?|upstream|vendor|third[-_]party|node_modules|repomix|\.git-worktrees|"
    r"\.agents|\.github|\.claude)/")
BOILER_RE = re.compile(r"(^|/)(AGENTS|CLAUDE|README|CONTRIBUTING|LICENSE|CHANGELOG)(\.[A-Za-z]+)?\.(md|org)$")
LEDGER_DIR_RE = re.compile(r"(^|/)(research|upstream-bugs|scratchpad|Planned-Work)/")


def classify_file(path: str) -> str:
    """Category of a tracked doc for the coverage section."""
    if NONSPEC_DIR_RE.search(path) or GENERATED_RE.search(path):
        return "vendored-or-generated"
    if BOILER_RE.search(path):
        return "boilerplate"
    if is_ledger_path(path) or LEDGER_DIR_RE.search(path):
        return "ledger-or-evidence"
    return "spec-like"


def mainline_ok(meta: dict) -> list[str]:
    w = []
    if meta["branch"] not in MAINLINE_BRANCHES:
        w.append(f"checked out on branch {meta['branch']!r}, not a mainline")
    if meta["behind_upstream"]:
        w.append(f"{meta['behind_upstream']} commits behind its upstream (local view; no fetch)")
    return w


def build() -> dict:
    R = Resolver()
    passes = load_passes()
    names_seen = Counter(c["name"] for c in passes)

    # ---- 1. drops -------------------------------------------------------
    kept_raw, dropped_raw = [], []
    for c in passes:
        first_repo = split_repo_field(c["repo"])[0] if split_repo_field(c["repo"]) else ""
        d = DROPS.get(c["name"])
        if first_repo in DROP_REPO:
            dropped_raw.append((c, DROP_REPO[first_repo], []))
        elif d and d.get("only_if_pass", c["pass"]) == c["pass"]:
            dropped_raw.append((c, d["reason"], d["superseded_by"]))
        else:
            kept_raw.append(c)

    # ---- 2. resolve and measure kept clusters ---------------------------
    clusters: list[dict] = []
    for c in kept_raw:
        repos = split_repo_field(c["repo"])
        seen: set[str] = set()
        files = []
        for raw in c["files"]:
            if raw in seen:
                continue
            seen.add(raw)
            files.append(R.resolve_one(raw, repos))
        primer = [R.resolve_one(raw, repos) for raw in dict.fromkeys(c["primer"])]
        clusters.append({"raw": c, "files": files, "primer": primer, "repos": repos})

    # ---- 3. per-cluster records ----------------------------------------
    out: list[dict] = []
    for item in clusters:
        c, files, primer = item["raw"], item["files"], item["primer"]
        name = c["name"]
        if names_seen[name] > 1 and not is_kebab(name):
            name = kebab(name)
        derived = [f for f in files if f.get("derived")]
        present = [f for f in files if f["exists"]]
        measured = sum(f["bytes"] for f in present if not f.get("derived")) // 4
        if derived:
            est, est_source = c["est_tokens"], "raw pass (the cluster lists a derived excerpt of an oversized file)"
        else:
            est, est_source = measured, "bytes/4 over existing files (estimate; M2 brings the real tokenizer)"
        used = sorted({f["checkout"] for f in files + primer if f.get("checkout")})
        main_co = Counter(f["checkout"] for f in present).most_common(1)
        source = main_co[0][0] if main_co else (used[0] if used else None)
        stale, moved, missing = [], [], []
        for f in files + primer:
            role = "primer" if any(f is q for q in primer) else "file"
            if f.get("moved_from"):
                moved.append({"from": f["moved_from"], "to": f["path"], "checkout": f["checkout"], "role": role})
            if not f["exists"]:
                missing.append({"path": f["raw"], "role": role, "why": f.get("why_missing", "")})
            elif f["path"] in R.checkouts[f["checkout"]]["dirty_files"]:
                stale.append({"path": f["path"], "checkout": f["checkout"],
                              "why": "modified in the working tree; the table reads the file on disk, repo_head does not contain it"})
        warnings = []
        for co in used:
            for w in mainline_ok(R.checkouts[co]):
                warnings.append(f"{co}: {w}")
        nfiles = len(files)
        miss_files = sum(1 for f in files if not f["exists"])
        wave = assign_wave(name, c["repo"], c["pass"], [f["raw"] for f in files])
        skip = skip_reason_of(name, files, c["notes"])
        if not present:
            status = "blocked"
        elif nfiles and miss_files / nfiles >= 0.5:
            status = "blocked"
        elif skip:
            status = "skip"
        else:
            status = "ready"
        rec = {
            "name": name,
            "repo": c["repo"],
            "wave": wave,
            "pass": c["pass"],
            "tier": None,
            "status": status,
            "skip_reason": skip,
            "persona": persona_of(c["rationale"]),
            "rationale": c["rationale"],
            "baseline": verify_baseline(baseline_for(name, c["repo"], c["notes"])),
            "source_checkout": source,
            "repo_head": {co: R.checkouts[co]["head"] for co in used},
            "est_tokens": est,
            "est_source": est_source,
            "est_tokens_pass": c["est_tokens"],
            "primer_tokens": sum(f["bytes"] for f in primer if f["exists"]) // 4,
            "files": [{"checkout": f["checkout"], "path": f["path"], "bytes": f["bytes"],
                       **({"derived": f["derived"]} if f.get("derived") else {})}
                      for f in present],
            "primer": [{"checkout": f["checkout"], "path": f["path"], "bytes": f["bytes"]}
                       for f in primer if f["exists"]],
            "missing": missing,
            "moved": moved,
            "stale": stale,
            "warnings": warnings,
            "seams_raw": c["seams"],
            "notes": c["notes"],
            "flags": [],
        }
        rec["est_tokens_with_primer"] = rec["est_tokens"] + rec["primer_tokens"]
        led = [f for f in present if not f.get("derived") and is_ledger_path(f["path"])]
        rec["exclude_ledgers"] = {"files": [f["path"] for f in led],
                                  "est_tokens": sum(f["bytes"] for f in led) // 4}
        rec["est_review_tokens"] = max(est - rec["exclude_ledgers"]["est_tokens"], 0)
        out.append(rec)

    by_name = {r["name"]: r for r in out}
    assert len(by_name) == len(out), "cluster names are not unique: " + ", ".join(
        n for n, k in Counter(r["name"] for r in out).items() if k > 1)
    for r in out:
        assert is_kebab(r["name"]), r["name"]

    # ---- 4. dropped clusters: verify what covers them ------------------
    file_owner: dict[str, set[str]] = defaultdict(set)
    for r in out:
        for f in r["files"]:
            file_owner[f"{f['checkout']}::{f['path']}"].add(r["name"])
    dropped: list[dict] = []
    dropped_keys: set[str] = set()
    for c, reason, sup in dropped_raw:
        repos = split_repo_field(c["repo"])
        recs = [R.resolve_one(p, repos) for p in dict.fromkeys(c["files"])]
        present = [f for f in recs if f["exists"]]
        covered = [f for f in present if file_owner.get(f"{f['checkout']}::{f['path']}")]
        dropped_keys.update(f"{f['checkout']}::{f['path']}" for f in present)
        d = {"name": c["name"], "pass": c["pass"], "repo": c["repo"], "reason": reason,
             "superseded_by": [s for s in sup if s in by_name],
             "files": len(recs), "files_present": len(present), "files_covered_elsewhere": len(covered),
             "est_tokens_pass": c["est_tokens"]}
        if repos and repos[0] == "ing3-specs":
            cs = tracked_files(REPO_ROOTS["codetracer-specs"])
            base = {p.rsplit("/", 1)[-1] for p in cs}
            d["files_with_counterpart_in_codetracer_specs"] = sum(
                1 for f in present if f["path"].rsplit("/", 1)[-1] in base)
        dropped.append(d)

    # ---- 5. seams, overlaps --------------------------------------------
    remap = {d["name"]: d["superseded_by"] for d in dropped if d["superseded_by"]}
    for r in out:
        resolved, external = [], []
        for s in r.pop("seams_raw"):
            if s in by_name and s != r["name"]:
                resolved.append(s)
            elif s in remap:
                resolved.extend(x for x in remap[s] if x != r["name"])
            elif s not in DROPS and s != r["name"]:
                external.append(s)
        r["seams"] = sorted(dict.fromkeys(resolved))
        r["seams_external"] = external
    shared: dict[str, dict[str, list[str]]] = defaultdict(lambda: defaultdict(list))
    unresolved_overlaps = []
    for key, owners in file_owner.items():
        if len(owners) > 1:
            for a in owners:
                for b2 in owners:
                    if a != b2:
                        shared[a][b2].append(key.split("::", 1)[1])
    for r in out:
        r["shared_files"] = [{"with": w, "files": sorted(p), "count": len(p)}
                             for w, p in sorted(shared[r["name"]].items())]
        for w, p in shared[r["name"]].items():
            small = min(len(by_name[w]["files"]), len(r["files"])) or 1
            if r["name"] < w and (len(p) / small > 0.5 and w not in r["seams"]
                                  and r["name"] not in by_name[w]["seams"]):
                unresolved_overlaps.append((r["name"], w, len(p)))
            elif len(p) / small > 0.3 and r["name"] < w:
                r["flags"].append(f"shares {len(p)} files with {w} (deliberate seam)")
                by_name[w]["flags"].append(f"shares {len(p)} files with {r['name']} (deliberate seam)")

    # ---- 6. tier, size rule, splits, merge candidates -------------------
    for r in out:
        est = r["est_review_tokens"]
        single = len([f for f in r["files"] if f["path"] not in r["exclude_ledgers"]["files"]]) == 1
        if r["status"] == "skip":
            r["tier"] = "S"
        elif r["status"] == "blocked":
            r["tier"] = "S"
            r["skip_reason"] = ("blocked: " + str(len(r["missing"])) + " of its files do not resolve in the "
                                "authoritative checkout (see missing)")
        else:
            r["tier"] = "B" if r["wave"] in FIRST_WAVES else "C"
        if r["tier"] != "S":
            if est > MAX_TOK:
                r["flags"].append("oversize")
                if single:
                    r["flags"].append("single-document: the spec itself is too large for one reviewer; "
                                      "needs a section-level splitter or is a finding about the spec")
                else:
                    r["split_proposal"] = split_proposal(
                        [{"exists": True, **f} for f in r["files"]
                         if f["path"] not in r["exclude_ledgers"]["files"]], r["name"])
            elif est < MIN_TOK:
                r["flags"].append("undersize")
        elif r["est_tokens"] > MAX_TOK:
            r["flags"].append("oversize")
    for r in out:
        if r["tier"] != "S" and r["est_review_tokens"] < MIN_TOK:
            cands = [o for o in out if o["name"] != r["name"] and o["tier"] != "S"
                     and o["wave"] == r["wave"]
                     and o["est_review_tokens"] + r["est_review_tokens"] <= MAX_TOK]
            cands.sort(key=lambda o: (o["name"] not in r["seams"] and r["name"] not in o["seams"],
                                      o["est_review_tokens"], o["name"]))
            r["merge_candidate"] = cands[0]["name"] if cands else None
    for r in out:
        if r["tier"] != "S":
            for f in r["files"]:
                if f["bytes"] // 4 > MAX_TOK and not is_ledger_path(f["path"]) and not f.get("derived"):
                    r["flags"].append(f"oversize-file: {f['path']} is {f['bytes'] // 4 // 1000}K tokens on its own")
        if re.search(r"(?i)section filter", r["notes"]):
            r["flags"].append("pass estimate counted a section of a file only (see notes)")
    for r in out:
        r["generated_files"] = [f["path"] for f in r["files"] if GENERATED_RE.search(f["path"])]

    # ---- 7. pilots ------------------------------------------------------
    pilots = []
    for n, why in PILOTS.items():
        r = by_name[n]
        assert r["status"] == "ready", f"pilot {n} is {r['status']}"
        r["tier"] = "A"
        pilots.append({"name": n, "repo": r["repo"], "wave": r["wave"], "est_tokens": r["est_tokens"],
                       "est_review_tokens": r["est_review_tokens"],
                       "files": len(r["files"]), "why": why})
    used_by_pilots = {f["checkout"] for n in PILOTS for f in by_name[n]["files"]}
    assert {"~/m/dev/reprobuild-specs", "~/m/dev/runquota", "~/m/dev/metacraft-specs"} <= used_by_pilots, \
        "the pilots must span reprobuild, runquota and metacraft-specs"

    order = {w: i for i, w in enumerate(WAVES)}
    out.sort(key=lambda r: (order[r["wave"]], r["tier"] == "S", r["name"]))

    table = {
        "schema": "spec-review-master-table/1",
        "token_estimator": "bytes/4 over existing files; an estimate until M2 brings the packer's tokenizer",
        "size_rule": {"min": MIN_TOK, "max": MAX_TOK, "split_target": SPLIT_TARGET},
        "waves": WAVES,
        "first_waves": sorted(FIRST_WAVES),
        "pilots": pilots,
        "checkouts": {k: {**v, "warnings": mainline_ok(v)} for k, v in sorted(R.checkouts.items())},
        "clusters": out,
        "dropped": sorted(dropped, key=lambda d: d["name"]),
    }
    table["coverage"] = coverage(R, out, dropped_keys)
    table["defects"] = defects(R, table, unresolved_overlaps)
    table["totals"] = totals(out)
    return table


def totals(out: list[dict]) -> dict:
    t = {"clusters": len(out), "est_tokens": sum(r["est_tokens"] for r in out),
         "est_review_tokens_non_skipped": sum(r["est_review_tokens"] for r in out if r["tier"] != "S"),
         "by_tier": {}, "by_wave": {}, "by_status": {}}
    for key, field in (("by_tier", "tier"), ("by_wave", "wave"), ("by_status", "status")):
        agg: dict[str, dict] = {}
        for r in out:
            a = agg.setdefault(r[field], {"clusters": 0, "est_tokens": 0})
            a["clusters"] += 1
            a["est_tokens"] += r["est_tokens"]
            a["est_review_tokens"] = a.get("est_review_tokens", 0) + (0 if r["tier"] == "S" else r["est_review_tokens"])
        t[key] = dict(sorted(agg.items()))
    return t


def untilde(key: str) -> Path:
    return HOME / key[2:] if key.startswith("~/") else Path(key)


EXTRA_SCOPE = ["~/m/dev/isonim-docs", "~/m/dev/isonim", "~/m/dev/metacraft-pm",
               "~/ah/dev/agent-harbor/agent-harbor-public"]


def coverage(R: Resolver, out: list[dict], dropped_keys: set[str]) -> dict:
    """Tracked md/org files per checkout that no live cluster lists."""
    live: dict[str, str] = {}
    primer_only: set[str] = set()
    for r in out:
        for f in r["files"]:
            live.setdefault(f"{f['checkout']}::{f['path']}", r["tier"])
    for r in out:
        for f in r["primer"]:
            k = f"{f['checkout']}::{f['path']}"
            if k not in live:
                primer_only.add(k)
    roots = list(R.checkouts)
    for extra in EXTRA_SCOPE:
        if untilde(extra).exists() and extra not in roots:
            roots.append(extra)
            R.checkouts.setdefault(extra, {"root": extra, **checkout_meta(untilde(extra))})
    per: list[dict] = []
    for key in sorted(roots):
        root = untilde(key)
        docs = [p for p in tracked_files(root) if p.endswith(SPEC_EXT)]
        if not docs:
            continue
        row = {"checkout": key, "tracked_docs": len(docs), "in_clusters": 0, "in_skipped_clusters": 0,
               "primer_only": 0, "dropped_only": 0, "uncovered": Counter(), "uncovered_tokens": Counter(),
               "uncovered_files": [], "uncovered_by_dir": Counter()}
        for p in docs:
            k = f"{key}::{p}"
            if k in live:
                row["in_skipped_clusters" if live[k] == "S" else "in_clusters"] += 1
            elif k in primer_only:
                row["primer_only"] += 1
            elif k in dropped_keys:
                row["dropped_only"] += 1
            else:
                try:
                    t = (root / p).stat().st_size // 4
                except OSError:
                    continue
                cat = classify_file(p)
                row["uncovered"][cat] += 1
                row["uncovered_tokens"][cat] += t
                if cat == "spec-like":
                    row["uncovered_files"].append((t, p))
                    row["uncovered_by_dir"][p.split("/", 1)[0] if "/" in p else "(root)"] += t
        row["uncovered_files"].sort(reverse=True)
        row["biggest_uncovered_spec_like"] = [{"path": p, "est_tokens": t}
                                              for t, p in row["uncovered_files"][:8]]
        row["uncovered_spec_like_files"] = row["uncovered"].get("spec-like", 0)
        row["uncovered_spec_like_tokens"] = row["uncovered_tokens"].get("spec-like", 0)
        row["uncovered"] = dict(sorted(row["uncovered"].items()))
        row["uncovered_tokens"] = dict(sorted(row["uncovered_tokens"].items()))
        row["uncovered_by_dir"] = dict(row["uncovered_by_dir"].most_common(6))
        del row["uncovered_files"]
        per.append(row)
    per.sort(key=lambda r: (-r["uncovered_spec_like_tokens"], r["checkout"]))
    return {"note": "md and org files tracked by git, per checkout. Categories of the uncovered ones: "
                    "spec-like (the actionable number), ledger-or-evidence, boilerplate, "
                    "vendored-or-generated.",
            "checkouts": per}


def defects(R: Resolver, table: dict, overlaps: list[tuple[str, str, int]]) -> list[dict]:
    """Defects in friction-log shape, derived from the data plus KNOWN_DEFECTS."""
    cl = table["clusters"]
    d: list[dict] = []

    def add(title, where, what, expected, category, agnostic, follow, evidence):
        d.append({"title": title, "where": where, "what": what, "expected": expected,
                  "category": category, "agnostic": agnostic, "follow": follow, "evidence": evidence})

    moved = [(r["name"], m) for r in cl for m in r["moved"]]
    if moved:
        by_repo = Counter(m["checkout"] for _, m in moved)
        add("The codetracer pass read a stale tree: paths moved",
            "clusters/clusters-codetracer.json against ~/m/dev/codetracer-specs",
            f"{len(moved)} listed paths no longer exist where the pass read them (the August "
            f"~/metacraft copy). codetracer-specs now keeps documents under spec/, milestones/, "
            f"design/ and research/. Each was re-located by unique basename (or unique longest "
            f"path suffix) and rewritten; the old path is in each cluster's `moved` list. "
            f"By checkout: {dict(by_repo)}",
            "paths in a cluster list resolve in the checkout the reviews read",
            "environment", "yes",
            "the script rewrites moved paths on every run; M2's bundle generator reads only the rewritten ones",
            "master-table.json, clusters[].moved")
    gone = [(r["name"], m["path"], m["why"]) for r in cl for m in r["missing"]]
    gone += [(x["name"], x["reason"], "") for x in []]
    if gone:
        pre = Counter(p.split("/")[0] + "/" + p.split("/")[1] if p.count("/") > 1 else p for _, p, _ in gone)
        add("Listed files that exist nowhere in the authoritative checkout",
            "clusters kept in the table", f"{len(gone)} listed paths do not resolve and have no unique "
            f"basename candidate. Largest groups by directory: "
            + ", ".join(f"{k} ({v})" for k, v in pre.most_common(6)),
            "a cluster lists only files that exist", "spec-gap", "yes",
            "clusters with at least half of their files missing are blocked; the rest carry the list in `missing`",
            "master-table.json, clusters[].missing")
    if table.get("dropped"):
        lost = [x for x in table["dropped"] if x["name"] in {"isonim-core-framework", "isonim-editor-spec"}]
        add("Front-Ends/IsoNim vanished from codetracer-specs",
            "codetracer-specs", "seven codetracer-pass clusters (about 0.6M tokens) listed documents under "
            "Front-Ends/IsoNim/, which the repository no longer has; the IsoNim specifications now "
            "live in isonim-pm and are clustered by the remaining pass",
            "one home per specification", "environment", "yes",
            "the seven clusters are dropped (see the dropped list); their seams point at the isonim-pm clusters",
            "master-table.json, dropped[]")
    off = [(k, v) for k, v in table["checkouts"].items() if v["warnings"]]
    if off:
        add("Authoritative checkouts are off their mainline or behind their upstream",
            "the checkouts the table reads",
            "; ".join(f"{k}: {', '.join(v['warnings'])}" for k, v in off[:40])
            + (f" (and {len(off) - 40} more)" if len(off) > 40 else ""),
            "a review reads a mainline tip", "environment", "yes",
            "none yet: this script never fetches or switches a checkout. The operator decides which "
            "checkouts to update before M2 packs; `repo_head` records what was actually read",
            "master-table.json, checkouts[].warnings")
    dirty = [(r["name"], s["path"]) for r in cl for s in r["stale"]]
    if dirty:
        add("Cluster files modified in the working tree",
            "checkouts of the table", f"{len(dirty)} cluster files have uncommitted changes "
            f"(example: {dirty[0][1]} in {dirty[0][0]}); the table reads the disk, `repo_head` does not contain them",
            "a finding names a revision that exists", "environment", "yes",
            "listed per cluster in `stale`", "master-table.json, clusters[].stale")
    mism = [(r["name"], r["est_tokens_pass"], r["est_tokens"]) for r in cl
            if r["est_source"].startswith("bytes") and r["est_tokens_pass"]
            and abs(r["est_tokens"] - r["est_tokens_pass"]) / max(r["est_tokens_pass"], 1) > 0.25]
    if mism:
        add("Token estimates of the passes disagree with the recomputed ones",
            "raw passes versus bytes/4 over the resolved files",
            f"{len(mism)} clusters differ by more than 25%: "
            + "; ".join(f"{n} {a // 1000}K to {b // 1000}K" for n, a, b in mism[:12])
            + ". Causes: moved files that were counted from another tree, section-only estimates "
              "(account-selection-policy counted one section of Credentials-Management.md), and "
              "files added since",
            "an estimate is comparable across passes", "tool-defect", "yes",
            "the table uses the recomputed number; `est_tokens_pass` keeps the original",
            "master-table.json, clusters[].est_tokens_pass")
    # duplicate documents by content hash
    import hashlib
    seen: dict[str, list[str]] = defaultdict(list)
    for r in cl:
        for f in r["files"]:
            if f["bytes"] >= 2000:
                p = untilde(f["checkout"]) / f["path"]
                try:
                    h = hashlib.sha1(p.read_bytes()).hexdigest()
                except OSError:
                    continue
                seen[h].append(f"{f['checkout']}::{f['path']}")
    dups = [sorted(set(v)) for v in seen.values() if len(set(v)) > 1]
    if dups:
        add("Byte-identical documents under different paths",
            "files listed in clusters",
            f"{len(dups)} groups, for example: " + " == ".join(dups[0][:3]),
            "one document per specification", "spec-gap", "yes",
            "none yet: whether to delete one copy is a repo-owner decision",
            "computed from file contents; groups: " + "; ".join(" == ".join(g[:3]) for g in dups[1:6]))
    big = [(r["name"], f["path"], f["bytes"] // 4) for r in cl if r["tier"] != "S" for f in r["files"]
           if f["bytes"] // 4 > MAX_TOK and not is_ledger_path(f["path"]) and not f.get("derived")]
    if big:
        add("Single specification documents larger than a reviewer can take",
            "files listed in non-skipped clusters",
            f"{len(big)} files exceed {MAX_TOK // 1000}K tokens alone: "
            + "; ".join(f"{p} ({n // 1000}K, in {c})" for c, p, n in sorted(big, key=lambda x: -x[2])[:10]),
            "a specification fits the cluster it belongs to", "spec-gap", "yes",
            "none yet: candidate findings (the spec itself is too large) or a section-level splitter "
            "(decision D2 covers ledgers only; the operator extends it or not)",
            "master-table.json, clusters[].flags")
    gen = [(r["name"], g) for r in cl for g in r["generated_files"]]
    if gen:
        add("Generated files listed in clusters",
            "clusters kept in the table",
            f"{len(gen)} files whose name marks them generated or a repomix dump, e.g. {gen[0][1]} in {gen[0][0]}",
            "a reviewer reads authored text; a generated file is derivable and bloats the bundle",
            "spec-gap", "yes", "listed per cluster in `generated_files`; the packer in M2 decides whether to drop them",
            "master-table.json, clusters[].generated_files")
    for a, b2, n in overlaps:
        add(f"Unexplained overlap between {a} and {b2}", "master table",
            f"{n} files appear in both clusters and neither names the other as a seam",
            "overlap only where a seam is deliberate", "spec-gap", "yes", "needs a manual merge or a seam", "n/a")
    for k in KNOWN_DEFECTS:
        add(k["title"], k["where"], k["what"], k["expected"], k["category"], k["agnostic"],
            k["follow"], k["evidence"])
    return d


# --------------------------------------------------------------------------
# Markdown rendering. Tables are padded the way prettier pads them (every
# column to its widest cell, whatever the line width) so that the repo's
# prettier hook leaves the generated file byte-identical and a re-run
# reproduces what is committed.
# --------------------------------------------------------------------------


def md_table(headers: list[str], rows: list[list[str]], aligns: str | None = None) -> list[str]:
    aligns = aligns or "l" * len(headers)

    def esc(c: object) -> str:
        # Outside code spans prettier writes a literal asterisk as \*.
        segs = re.split(r"(`[^`]*`)", str(c).replace("|", "\\|").replace("\n", " "))
        return "".join(x if x.startswith("`") else x.replace("*", "\\*") for x in segs)
    cells = [[esc(h) for h in headers]] + [[esc(c) for c in r] for r in rows]
    widths = [max(3, *(len(r[i]) for r in cells)) for i in range(len(headers))]

    def aligned_line(r: list[str]) -> str:
        def pad(i: int) -> str:
            gap = widths[i] - len(r[i])
            if aligns[i] == "r":
                return " " * gap + r[i]
            if aligns[i] == "c":
                return " " * (gap // 2) + r[i] + " " * (gap - gap // 2)
            return r[i] + " " * gap
        parts = [pad(i) for i in range(len(r))]
        return "| " + " | ".join(parts) + " |"

    def delim(w: int, a: str) -> str:
        return {"l": "-" * w, "r": "-" * (w - 1) + ":", "c": ":" + "-" * (w - 2) + ":"}[a]
    lines = [aligned_line(cells[0]),
             "| " + " | ".join(delim(widths[i], aligns[i]) for i in range(len(headers))) + " |"]
    lines += [aligned_line(r) for r in cells[1:]]
    return lines


def k(n: int) -> str:
    return f"{round(n / 1000)}K" if n >= 1000 else str(n)


def short_repo(repo: str) -> str:
    return re.split(r"\s+\(", repo)[0]


def code(s: str) -> str:
    return f"`{s}`"


def render_md(t: dict) -> str:
    cl = t["clusters"]
    by = {r["name"]: r for r in cl}
    L: list[str] = ["<!-- cspell:disable -->", "",
                    "# Master cluster table", "",
                    "Generated by `tools/build_master_table.py` from the raw passes in `clusters/`; do not edit by "
                    "hand, edit the script's editorial tables and re-run it. `master-table.json` is the only "
                    "cluster list later milestones read. Dates are absolute; the survey date is "
                    f"{SURVEY_DATE}. Token counts are bytes/4 over the files that exist: an estimate until the "
                    "packer's tokenizer arrives in M2. `est review` excludes the status, milestone and issue "
                    "files that decision D2 (default: skip) leaves out; `est total` includes them.", ""]
    tot = t["totals"]
    # ---- numbers -------------------------------------------------------
    L += ["## Numbers", "",
          f"{tot['clusters']} clusters in the table, {len(t['dropped'])} raw clusters dropped, "
          f"{tot['est_tokens']:,} estimated tokens in all and {tot['est_review_tokens_non_skipped']:,} "
          "in the clusters that are not skipped (after D2 ledger exclusion).", ""]
    tiers = ["A", "B", "C", "S"]
    rows = []
    for w in t["waves"]:
        rs = [r for r in cl if r["wave"] == w]
        rows.append([w] + [str(sum(1 for r in rs if r["tier"] == x)) for x in tiers]
                    + [str(len(rs)), f"{sum(r['est_review_tokens'] for r in rs if r['tier'] != 'S'):,}"])
    rows.append(["total"] + [str(tot["by_tier"].get(x, {"clusters": 0})["clusters"]) for x in tiers]
                + [str(tot["clusters"]), f"{tot['est_review_tokens_non_skipped']:,}"])
    L += md_table(["wave", "A", "B", "C", "S", "clusters", "est review tokens (not S)"], rows, "lrrrrrr") + [""]
    L += ["Tiers: A is a pilot, B belongs to the first wave, C is later, S is skipped or blocked. "
          "First-wave waves (a proposal, not a constraint): "
          + ", ".join(t["first_waves"]) + ". They are the waves with an existing baseline, "
          "the specs under most active change, and the small, self-contained policy set.", ""]
    # ---- pilots --------------------------------------------------------
    L += ["## Pilots (tier A)", "",
          "One cluster in each of three repositories. The first two are the proposals recorded in the "
          "plan, kept unchanged; the third was open (\"one back-office database cluster\") and is chosen here.", ""]
    for p in t["pilots"]:
        r = by[p["name"]]
        L += [f"- {code(p['name'])} ({p['repo']}, {k(p['est_review_tokens'])} tokens, {p['files']} files, "
              f"baseline: {r['baseline']['ref'] or 'none'}): {p['why']}."]
    L += [""]
    # ---- summary -------------------------------------------------------
    L += ["## Summary table", "",
          "Every cluster, grouped by wave in review order. Files counts only files that exist. `est total` "
          "includes ledgers; `est review` excludes them (D2). Baseline `repeated` means a past campaign ran "
          "the bundle several times; `whole` means a whole-repository bundle exists but no per-topic review.", ""]
    rows = []
    for r in cl:
        b = r["baseline"]
        base = "none" if b["kind"] == "none" else ("repeated" if b["strength"] == "repeated" else "whole")
        rows.append([code(r["name"]), short_repo(r["repo"]), r["wave"], r["tier"], k(r["est_tokens"]),
                     k(r["est_review_tokens"]), str(len(r["files"])), base])
    L += md_table(["name", "repo", "wave", "tier", "est total", "est review", "files", "baseline"], rows,
                  "lllcrrrl") + [""]
    # ---- waves ---------------------------------------------------------
    L += ["## Waves", "",
          "Neighbours with seams are in the same wave. Per cluster: the persona who could judge it, flags "
          "(oversize, undersize, shared files), a proposed split for oversize multi-file clusters and a "
          "merge candidate for undersize ones. The primer, files, seams and revisions are in "
          "`master-table.json`.", ""]
    for w in t["waves"]:
        rs = [r for r in cl if r["wave"] == w]
        if not rs:
            continue
        L += [f"### {w}", ""]
        rows = []
        for r in rs:
            notes = []
            if r["status"] == "skip" or r["status"] == "blocked":
                notes.append(f"{r['status']}: {r['skip_reason']}")
            notes += r["flags"]
            if r.get("split_proposal"):
                notes.append("proposed split: " + ", ".join(
                    f"{p['suffix']} {k(p['est_tokens'])} ({p['files']} files)" for p in r["split_proposal"]))
            if r.get("merge_candidate"):
                notes.append(f"merge candidate: {r['merge_candidate']}")
            if r["exclude_ledgers"]["files"]:
                notes.append(f"D2 excludes {len(r['exclude_ledgers']['files'])} ledger files "
                             f"({k(r['exclude_ledgers']['est_tokens'])})")
            if r["missing"]:
                notes.append(f"{len(r['missing'])} missing files")
            if r["stale"]:
                notes.append(f"{len(r['stale'])} files modified on disk")
            rows.append([code(r["name"]), r["tier"], k(r["est_review_tokens"]), r["persona"],
                         r["source_checkout"] or "-", "; ".join(notes) or "-"])
        L += md_table(["cluster", "tier", "est review", "persona", "source checkout", "notes"], rows, "lcrlll") + [""]
    # ---- skipped and blocked -------------------------------------------
    sk = [r for r in cl if r["tier"] == "S"]
    L += ["## Skipped and blocked", "",
          f"{len(sk)} clusters are tier S. None is blocked by unresolvable files; the two clusters with a "
          "missing file are listed in the defects. Decision D2 is still open (below); these clusters follow "
          "its default.", ""]
    L += md_table(["cluster", "wave", "est total", "reason"],
                  [[code(r["name"]), r["wave"], k(r["est_tokens"]), r["skip_reason"] or ""] for r in sk],
                  "llrl") + [""]
    L += ["### Dropped raw clusters", "",
          "Dropped from the five passes, with the reason and how much of the dropped cluster's files the "
          "successors cover. The 73 ing3-specs clusters are summarised in one row.", ""]
    rows = []
    ing = [d for d in t["dropped"] if d["repo"] == "ing3-specs"]
    for d in t["dropped"]:
        if d["repo"] == "ing3-specs":
            continue
        rows.append([code(d["name"]), d["pass"], f"{d['files_covered_elsewhere']}/{d['files_present']} of "
                     f"{d['files']}", ", ".join(d["superseded_by"]) or "-", d["reason"]])
    if ing:
        rows.append(["73 `ing3-specs` clusters" if len(ing) == 73 else f"{len(ing)} `ing3-specs` clusters",
                     "metacraft", f"{sum(d.get('files_with_counterpart_in_codetracer_specs', 0) for d in ing)}"
                     f"/{sum(d['files_present'] for d in ing)} files have a same-named file in codetracer-specs",
                     "the codetracer-specs clusters", DROP_REPO["ing3-specs"]])
    L += md_table(["dropped", "pass", "files covered elsewhere", "superseded by", "reason"], rows) + [""]
    # ---- splits and merges ---------------------------------------------
    ov = [r for r in cl if r["tier"] != "S" and r.get("split_proposal")]
    L += ["## Size rule", "",
          f"Reviewable is {MIN_TOK // 1000}K to {MAX_TOK // 1000}K estimated tokens after D2 exclusion. "
          f"{len(ov)} non-skipped multi-file clusters exceed the upper bound and carry a proposed split "
          f"(greedy, directory-ordered, target {SPLIT_TARGET // 1000}K per part; the part file lists are in "
          "the JSON). Single-document oversize clusters:", ""]
    sd = [r for r in cl if any(f.startswith("single-document") for f in r["flags"])]
    L += [f"- {code(r['name'])}: {k(r['est_review_tokens'])} in one file. A spec that does not fit a reviewer "
          "is itself a finding (friction log, 2026-11-25); the operator decides between a section-level "
          "splitter and recording it as a finding." for r in sd] or ["- none"]
    L += [""]
    un = [r for r in cl if r["tier"] != "S" and "undersize" in r["flags"]]
    L += [f"{len(un)} clusters are under {MIN_TOK // 1000}K and carry a merge candidate (a same-wave "
          "neighbour, preferring a named seam, whose sum stays within the upper bound).", ""]
    # ---- checkouts -----------------------------------------------------
    L += ["## Checkouts read", "",
          "Authoritative checkouts per decision D3: the metacraft group in `~/m/dev`, agent-harbor specs in "
          "`~/ah/dev/agent-harbor` (platform specs through its `platform` submodule), policies in "
          "`~/ah/dev/metacraft-dev-guidelines`. Repos with no `~/m/dev` checkout use the location the "
          "remaining pass named and carry it as `source_checkout` in every cluster. `behind` is the local "
          "view of the upstream (nothing was fetched).", ""]
    rows = [[co, v["head"][:10] if v["head"] else "-", v["branch"],
             "-" if v["behind_upstream"] is None else str(v["behind_upstream"]), str(len(v["dirty_files"])),
             str(sum(1 for r in cl if co in r["repo_head"]))]
            for co, v in t["checkouts"].items()]
    L += md_table(["checkout", "head", "branch", "behind", "dirty", "clusters"], rows, "lllrrr") + [""]
    # ---- coverage ------------------------------------------------------
    cov = t["coverage"]["checkouts"]
    L += ["## Coverage", "", t["coverage"]["note"], "",
          "A tracked document is in a cluster, in a skipped (tier S) cluster, a primer only, a dropped cluster "
          "only, or uncovered. The uncovered spec-like documents are the work not yet partitioned.", ""]
    rows = [[c["checkout"], str(c["tracked_docs"]), str(c["in_clusters"]), str(c["in_skipped_clusters"]),
             str(c["primer_only"]), str(c["dropped_only"]), str(c["uncovered_spec_like_files"]),
             k(c["uncovered_spec_like_tokens"]),
             str(sum(v for kk, v in c["uncovered"].items() if kk != "spec-like"))]
            for c in cov]
    L += md_table(["checkout", "docs", "in clusters", "in tier S", "primer only", "dropped only",
                   "uncovered spec-like", "tokens", "uncovered other"], rows, "lrrrrrrrr") + [""]
    L += ["Biggest uncovered spec-like documents and directories, per checkout with at least one:", ""]
    for c in cov:
        if not c["uncovered_spec_like_files"]:
            continue
        big = ", ".join(f"{code(x['path'])} ({k(x['est_tokens'])})" for x in c["biggest_uncovered_spec_like"][:5])
        dirs = ", ".join(f"{d} ({k(v)})" for d, v in c["uncovered_by_dir"].items())
        L += [f"- {c['checkout']}: {c['uncovered_spec_like_files']} files. Largest: {big}. By directory: {dirs}."]
    L += [""]
    # ---- codetracer re-resolution --------------------------------------
    moved = [(r["name"], m) for r in cl for m in r["moved"]]
    gone = [(r["name"], m) for r in cl for m in r["missing"]]
    L += ["## Re-resolution of the codetracer pass", "",
          "The codetracer pass read `~/metacraft`. Every path was re-resolved against the live checkouts. "
          f"{len(moved)} paths moved and {len(gone)} vanished among the clusters kept; the 7 IsoNim clusters "
          "whose directory vanished entirely are in the dropped list. Moves by directory:", ""]
    mv = Counter()
    for _, m in moved:
        mv[(str(Path(m["from"]).parent), str(Path(m["to"]).parent))] += 1
    L += md_table(["old directory", "new directory", "files"],
                  [[code(a), code(b), str(n)] for (a, b), n in sorted(mv.items())], "llr") + [""]
    L += ["Vanished (no file with that name, or no unique one, in the checkout):", ""]
    L += [f"- {code(m['path'])} in {code(n)}: {m['why']}" for n, m in gone] or ["- none"]
    L += ["", "The path of every moved file is in the JSON, in each cluster's `moved` list "
          "(`from` and `to`).", ""]
    # ---- defects -------------------------------------------------------
    L += ["## Defects found", "",
          "In the format of `friction-log.md`. These are findings of the table build; move the ones that "
          "belong in the friction log when committing M1.", ""]
    for d in t["defects"]:
        L += [f"### {SURVEY_DATE} {d['title']}", "",
              f"- Where: {d['where']}",
              f"- What happened: {d['what']} (evidence: {d['evidence']})",
              f"- Expected: {d['expected']}",
              f"- Category: {d['category']}",
              f"- Project-agnostic? {d['agnostic']}",
              f"- Follow-up: {d['follow']}", ""]
    # ---- decisions -----------------------------------------------------
    led = [r for r in cl if r["tier"] == "S" and "ledger" in (r["skip_reason"] or "")]
    L += ["## Operator decisions this table depends on", "",
          f"- D2 (ledgers): the table follows the default, skip. {len(led)} clusters "
          f"({sum(r['est_tokens'] for r in led):,} est tokens) are tier S for being ledgers, and "
          f"{sum(1 for r in cl if r['tier'] != 'S' and r['exclude_ledgers']['files'])} further clusters "
          "exclude ledger files from their review size. Building a section-level splitter would turn these "
          "back on; the largest are "
          + ", ".join(f"{r['name']} ({k(r['est_tokens'])})" for r in sorted(led, key=lambda x: -x["est_tokens"])[:4])
          + ".",
          "- D7 (ah-mon): no such repository, specification or identifier exists. The table clusters "
          "`io-mon-and-stackable-hooks` and the agent-harbor monitoring specs "
          "(`llm-request-capture-active-proxy`, `agent-supervision-anti-halting`, `session-core`). `wslock-io-mon` "
          "is a worktree of io-mon and is covered through it. If the operator means a not-yet-created repo, "
          "the answer changes only the coverage section.",
          "- D3 (checkouts): applied as the default (`~/m/dev`). Several checkouts are off their mainline "
          "branch or behind their upstream (see the checkouts table and defects); nothing was fetched or "
          "switched. Decide whether to update them before M2 packs.",
          "- Tier B versus C and the pilots are proposals made here, not decisions.", ""]
    return "\n".join(L).rstrip("\n") + "\n"


def dump_json(obj: object, indent: int = 0, inline_limit: int = 150) -> str:
    """JSON where any container that fits ``inline_limit`` characters stays on one line.

    Keeps the file list entries one per line, so the table stays diffable and
    under the repository's 1 MB large-file guard.
    """
    flat = json.dumps(obj, ensure_ascii=False)
    if not isinstance(obj, (dict, list)) or not obj or len(flat) + indent <= inline_limit:
        return flat
    pad = " " * (indent + 1)
    if isinstance(obj, dict):
        body = [f"{pad}{json.dumps(k, ensure_ascii=False)}: {dump_json(v, indent + 1, inline_limit)}"
                for k, v in obj.items()]
        return "{\n" + ",\n".join(body) + "\n" + " " * indent + "}"
    body = [pad + dump_json(v, indent + 1, inline_limit) for v in obj]
    return "[\n" + ",\n".join(body) + "\n" + " " * indent + "]"


def to_json_form(t: dict) -> dict:
    """Compact on-disk form (the repository refuses files over 1 MB).

    ``files`` and ``primer`` become ``{checkout: [[path, bytes, flag...], ...]}``
    in the order of the cluster; a trailing ``"L"`` marks a status, milestone
    or issue ledger that decision D2 excludes from the review size and
    ``"D"`` a derived excerpt. ``moved`` becomes ``[from, to]`` pairs.
    ``files_of`` reads the form back.
    """
    out = dict(t)
    out["file_format"] = ("files and primer: {checkout: [[path, bytes, flags]]}; flags: L = ledger "
                          "(excluded from est_review_tokens by D2), D = derived excerpt; "
                          "moved: [[from, to]] (primer entries last)")
    cls = []
    for r in t["clusters"]:
        r = dict(r)
        for key in ("files", "primer"):
            grouped: dict[str, list] = {}
            for f in r[key]:
                flags = (["L"] if is_ledger_path(f["path"]) and not f.get("derived") else []) \
                    + (["D"] if f.get("derived") else [])
                grouped.setdefault(f["checkout"], []).append([f["path"], f["bytes"], *flags])
            r[key] = grouped
        r["moved"] = [[m["from"], m["to"]] for m in r["moved"]]
        r["exclude_ledgers"] = {"count": len(r["exclude_ledgers"]["files"]),
                                "est_tokens": r["exclude_ledgers"]["est_tokens"]}
        cls.append(r)
    out["clusters"] = cls
    return out


def files_of(cluster: dict, key: str = "files") -> list[tuple[str, str, int]]:
    """(checkout, path, bytes) of a cluster read back from master-table.json."""
    return [(co, e[0], e[1]) for co, entries in cluster[key].items() for e in entries]


def write(table: dict | None = None) -> None:
    t = table or build()
    (DATA / "master-table.json").write_text(dump_json(to_json_form(t)) + "\n")
    (DATA / "master-table.md").write_text(render_md(t))


# --------------------------------------------------------------------------
# Mainline mode (master table v2): resolve every listed file at the MAINLINE
# ref of its repository instead of the operator's working tree. Read-only git
# plumbing only (rev-parse, log, ls-tree, cat-file, rev-list): no checkout,
# fetch, stash or reset, so the operator's checkouts are never touched.
#
#   python3 -I tools/build_master_table.py --mainline REFS.json
#
# REFS.json maps a checkout (the table's "~/..." spelling) to a git ref such
# as "origin/dev". ``--ref CHECKOUT=REF`` adds or overrides one entry. A
# checkout with no ref is NOT guessed (origin/HEAD is often ``stable``): its
# files keep their v1 size, flagged "U", and the cluster is needs_attention.
# --------------------------------------------------------------------------
V2_SCHEMA = "spec-review-master-table/2"
RULE_SPEC_PREFIX = "spec-prefix"
RULE_RENAME = "rename-history"
RULE_BASENAME = "unique-basename"
SIZE_FLAG_PREFIXES = ("oversize", "undersize", "single-document")
RENAME_SCAN_TIMEOUT = 900


class RefError(Exception):
    """The ref cannot be read (unknown ref, unreadable repository)."""


class RefRepo:
    """One repository read at one ref, through read-only git commands.

    ``root`` is the operator's checkout (it holds the objects); nothing in
    it is changed. Indexes are built lazily and cached because the same
    repository serves many clusters.
    """

    def __init__(self, root: Path, ref: str) -> None:
        self.root, self.ref = root, ref
        r = self._run("log", "-1", "--format=%H%n%cI", ref, "--", check=False)
        lines = r.stdout.decode("utf-8", "replace").split("\n")
        if r.returncode != 0 or len(lines) < 2 or not lines[0]:
            raise RefError(f"cannot resolve ref {ref!r} in {root}: "
                           f"{r.stderr.decode('utf-8', 'replace').strip()}")
        self.commit, self.date = lines[0], lines[1]
        self._tree: dict[str, tuple[str, str, str]] | None = None
        self._base: dict[str, list[str]] | None = None
        self._renames: list[tuple[str, str]] | None = None
        self._head_paths: set[str] | None = None
        self.rename_scan_note = ""

    def _run(self, *args: str, input: bytes | None = None, check: bool = True,
             timeout: int = 300) -> subprocess.CompletedProcess:
        r = subprocess.run(["git", "-C", str(self.root), *args], capture_output=True,
                           input=input, timeout=timeout)
        if check and r.returncode != 0:
            raise RefError(f"git {' '.join(args[:2])} failed in {self.root}: "
                           f"{r.stderr.decode('utf-8', 'replace').strip()}")
        return r

    @property
    def tree(self) -> dict[str, tuple[str, str, str]]:
        """``path -> (mode, type, sha)`` for the whole tree at the ref (literal names)."""
        if self._tree is None:
            out = self._run("ls-tree", "-r", "-z", "--full-tree", self.commit).stdout
            tree = {}
            for rec in out.split(b"\0"):
                if rec:
                    meta, _, name = rec.partition(b"\t")
                    mode, typ, sha = meta.decode("ascii").split(" ")
                    tree[name.decode("utf-8", "surrogateescape")] = (mode, typ, sha)
            self._tree = tree
        return self._tree

    def is_regular(self, path: str) -> bool:
        e = self.tree.get(path)
        return bool(e) and e[1] == "blob" and e[0] in ("100644", "100755")

    def sizes(self, shas: list[str]) -> dict[str, int]:
        """Blob sizes via ``git cat-file --batch-check`` (``git cat-file -s`` for many)."""
        uniq = sorted(set(shas))
        if not uniq:
            return {}
        out = self._run("cat-file", "--batch-check=%(objectname) %(objecttype) %(objectsize)",
                        input=("\n".join(uniq) + "\n").encode("ascii")).stdout.decode("ascii")
        res = {}
        for line in out.splitlines():
            parts = line.split(" ")
            if len(parts) == 3 and parts[1] == "blob" and parts[2].isdigit():
                res[parts[0]] = int(parts[2])
        return res

    def size_of(self, path: str) -> int:
        return self.sizes([self.tree[path][2]])[self.tree[path][2]]

    def by_basename(self) -> dict[str, list[str]]:
        if self._base is None:
            base: dict[str, list[str]] = defaultdict(list)
            for p in self.tree:
                if self.is_regular(p):
                    base[p.rsplit("/", 1)[-1]].append(p)
            self._base = base
        return self._base

    def renames(self) -> list[tuple[str, str]]:
        """``(old, new)`` of every rename in the history of the ref, newest first.

        One ``git log -M --diff-filter=R`` over the whole history, not
        ``--follow`` per path: ``--follow`` starts from the path's name at the
        tip and sees only the creation side of a rename, so it cannot find
        where a path that no longer exists went.
        """
        if self._renames is None:
            self._renames = []
            try:
                out = self._run("-c", "core.quotepath=off", "log", "-M", "--diff-filter=R",
                                "--name-status", "--format=", self.commit,
                                timeout=RENAME_SCAN_TIMEOUT).stdout.decode("utf-8", "replace")
                for line in out.splitlines():
                    f = line.split("\t")
                    if len(f) == 3 and f[0].startswith("R"):
                        self._renames.append((f[1], f[2]))
            except (subprocess.SubprocessError, RefError) as e:
                self.rename_scan_note = f"rename scan failed: {e}"
        return self._renames

    def rename_target(self, path: str) -> str | None:
        """Follow the rename chain of ``path`` (newest rename first) to a path in the tree."""
        ren = self.renames()
        cur, pos = path, -1
        for _ in range(50):
            # entries are newest first: a later step of the chain is NEWER, so
            # it must sit at a smaller index than the step before it.
            cands = [(i, new) for i, (old, new) in enumerate(ren) if old == cur and (pos < 0 or i < pos)]
            nxt = min(cands, default=None)
            if nxt is None:
                return None
            pos, cur = nxt
            if self.is_regular(cur):
                return cur
        return None

    def last_change(self, path: str) -> str | None:
        """Short commit that last touched ``path`` in the ref's history, if any."""
        r = self._run("log", "-1", "--format=%h", self.commit, "--", path, check=False)
        return r.stdout.decode().strip() or None

    def head_paths(self) -> set[str]:
        """Paths tracked at the operator checkout's HEAD (to tell what mainline gained)."""
        if self._head_paths is None:
            r = self._run("ls-tree", "-r", "-z", "--name-only", "--full-tree", "HEAD", check=False)
            self._head_paths = {p.decode("utf-8", "surrogateescape") for p in r.stdout.split(b"\0") if p}
        return self._head_paths

    def local_ahead(self) -> dict | None:
        """Commits of the local branch named like the ref's branch that are not on the ref."""
        remote, _, branch = self.ref.rpartition("/")
        local = self._run("rev-parse", "--verify", "-q", f"refs/heads/{branch}", check=False)
        if not branch or local.returncode != 0:
            return None
        ahead = self._run("rev-list", "--count", f"{self.ref}..refs/heads/{branch}", check=False)
        behind = self._run("rev-list", "--count", f"refs/heads/{branch}..{self.ref}", check=False)
        try:
            return {"branch": branch, "ref": self.ref, "ahead": int(ahead.stdout), "behind": int(behind.stdout)}
        except ValueError:
            return None

    def resolve(self, path: str) -> dict:
        """Where ``path`` is at the ref.

        ``{"status": "kept"|"remapped"|"missing", "path": ..., "rule": ...,
        "candidates": [...], "reason": ...}``. Rules, tried in order: the
        path itself; ``spec/<path>``; the rename history; a basename that is
        unique among regular files of the tree. Several equally good
        candidates are never guessed between: they are listed.
        """
        if self.is_regular(path):
            return {"status": "kept", "path": path}
        sp = "spec/" + path
        if self.is_regular(sp):
            return {"status": "remapped", "path": sp, "rule": RULE_SPEC_PREFIX}
        mv = self.rename_target(path)
        if mv:
            return {"status": "remapped", "path": mv, "rule": RULE_RENAME}
        base = path.rsplit("/", 1)[-1]
        cands = [c for c in self.by_basename().get(base, []) if c != path]
        if BOILER_RE.search(path):
            cands_note = "generic file name (README, AGENTS, ...): no basename match attempted"
            cands = []
        else:
            cands_note = ""
        if len(cands) == 1:
            return {"status": "remapped", "path": cands[0], "rule": RULE_BASENAME}
        why = self.missing_reason(path)
        res = {"status": "missing", "reason": why}
        if len(cands) > 1:
            res["candidates"] = cands[:8]
            res["reason"] = f"ambiguous basename ({len(cands)} candidates); " + why
        elif cands_note:
            res["reason"] = cands_note + "; " + why
        if path in self.tree:
            res["reason"] = f"not a regular file at the ref (mode {self.tree[path][0]}, {self.tree[path][1]})"
        return res

    def missing_reason(self, path: str) -> str:
        last = self.last_change(path)
        if last:
            return f"deleted at ref (last changed in {last})"
        local = (self.root / path).exists()
        if local:
            adv = self.local_ahead()
            div = (f"; repo diverged: local {adv['branch']} is {adv['ahead']} commits ahead of and "
                   f"{adv['behind']} behind {adv['ref']}") if adv and adv["ahead"] else ""
            return "only in the operator's checkout (never in the ref's history)" + div
        return "not at the ref and not in the operator's checkout"


# ---------------------------------------------------------------------------
# Deriving a repository's mainline ref from the workspace metadata
# ---------------------------------------------------------------------------

def fragment_mainline(fragment: dict, profiles: dict) -> tuple[str | None, str]:
    """``(branch, evidence)``: the mainline a ``repos/<r>.toml`` fragment declares.

    A fragment either declares ``mainline`` itself or names a ``profile`` of
    ``repro-workspace.toml`` that does (reprobuild-pm
    ``spec/Workspace-Branch-Roles.md``). Anything else yields ``(None, why)``:
    nothing is inferred from ``origin/HEAD``, which is the GitHub default
    branch (``stable`` for product repositories) and not a branch role.
    """
    repo = fragment.get("repo", {})
    if repo.get("mainline"):
        return repo["mainline"], f"fragment declares mainline = \"{repo['mainline']}\""
    prof = repo.get("profile")
    if prof:
        branch = profiles.get(prof, {}).get("mainline")
        if branch:
            return branch, f"fragment names profile \"{prof}\" whose mainline is \"{branch}\""
        return None, f"fragment names profile \"{prof}\", which declares no mainline in the settings file"
    return None, "fragment declares neither mainline nor profile"


def _git_in(root: Path, *args: str, timeout: int = 120) -> subprocess.CompletedProcess:
    return subprocess.run(["git", "-C", str(root), *args], capture_output=True, timeout=timeout)


def ensure_remote_branch(root: Path, remote: str, branch: str, fetch: bool = True) -> dict:
    """Make sure ``refs/remotes/<remote>/<branch>`` exists; fetch that one branch if it does not.

    The remote-tracking ref is used when present (no network). Otherwise
    ``git ls-remote`` asks the configured remote whether the branch exists
    and, if so and ``fetch`` is set, exactly that branch is fetched into its
    remote-tracking ref (no other ref, no working-tree change). Returns
    ``{"ref", "present", "fetched", "ls_remote", "error"}``.
    """
    ref = f"{remote}/{branch}"
    out = {"ref": ref, "present": False, "fetched": False, "ls_remote": None, "error": ""}
    if _git_in(root, "rev-parse", "--verify", "-q", f"refs/remotes/{ref}^{{commit}}").returncode == 0:
        out["present"] = True
        return out
    lr = _git_in(root, "ls-remote", "--heads", remote, f"refs/heads/{branch}")
    if lr.returncode != 0:
        out["error"] = "ls-remote failed: " + lr.stderr.decode("utf-8", "replace").strip()
        return out
    line = lr.stdout.decode().strip()
    out["ls_remote"] = line.split()[0] if line else ""
    if not line:
        out["error"] = f"branch {branch} does not exist on remote {remote}"
        return out
    if fetch:
        fr = _git_in(root, "fetch", "--no-tags", remote, f"+refs/heads/{branch}:refs/remotes/{ref}", timeout=600)
        if fr.returncode != 0:
            out["error"] = "fetch failed: " + fr.stderr.decode("utf-8", "replace").strip()
            return out
        out["fetched"] = True
        out["present"] = True
    return out


def describe_mainline(root: Path, remote: str, branch: str) -> dict:
    """What the checkout at ``root`` looks like relative to ``<remote>/<branch>`` (read-only).

    Keys: ``commit``, ``date``, ``head_branch`` (None when detached),
    ``on_other_branch``, ``head_ahead`` / ``head_behind`` (HEAD against the
    ref), ``origin_head`` (the remote's default branch as last fetched, or
    None) and ``local_branch_ahead`` (commits of the same-named local branch
    not on the ref, None without such a branch).
    """
    ref = f"{remote}/{branch}"
    r = _git_in(root, "log", "-1", "--format=%H%n%cI", f"refs/remotes/{ref}", "--")
    if r.returncode != 0:
        raise RefError(f"cannot resolve {ref} in {root}: {r.stderr.decode('utf-8', 'replace').strip()}")
    commit, date = r.stdout.decode().split("\n")[:2]
    hb = _git_in(root, "symbolic-ref", "-q", "--short", "HEAD")
    head_branch = (hb.stdout.decode().strip() or None) if hb.returncode == 0 else None

    def count(spec: str) -> int | None:
        c = _git_in(root, "rev-list", "--count", spec)
        return int(c.stdout) if c.returncode == 0 and c.stdout.strip().isdigit() else None

    oh = _git_in(root, "symbolic-ref", "-q", "--short", f"refs/remotes/{remote}/HEAD")
    local = _git_in(root, "rev-parse", "--verify", "-q", f"refs/heads/{branch}")
    return {"commit": commit, "date": date, "head_branch": head_branch,
            "on_other_branch": head_branch != branch,
            "head_ahead": count(f"refs/remotes/{ref}..HEAD"), "head_behind": count(f"HEAD..refs/remotes/{ref}"),
            "origin_head": (oh.stdout.decode().strip() or None) if oh.returncode == 0 else None,
            "local_branch_ahead": count(f"refs/remotes/{ref}..refs/heads/{branch}") if local.returncode == 0 else None}


def unpushed_commits(root: Path, ignore_remotes: tuple[str, ...] = ()) -> dict[str, int]:
    """Local branches with commits no remote-tracking ref contains: ``{branch: count}``.

    ``ignore_remotes`` names remotes whose tracking refs do not count as "on
    the remote", such as a local object cache that is no upstream.
    """
    r = _git_in(root, "for-each-ref", "--format=%(refname:short)", "refs/heads")
    excl = [f"--exclude={n}/*" for n in ignore_remotes]
    out: dict[str, int] = {}
    for br in r.stdout.decode().split():
        c = _git_in(root, "rev-list", "--count", f"refs/heads/{br}", "--not", *excl, "--remotes")
        if c.returncode == 0 and c.stdout.strip().isdigit() and int(c.stdout):
            out[br] = int(c.stdout)
    return out


def _flags_of(entry: list) -> list[str]:
    return [x for x in entry[2:] if isinstance(x, str)]


def _remap_entries(cl: dict, key: str, repos: dict[str, RefRepo | None]) -> tuple[dict, list, list, list, int]:
    """Resolve the ``files`` or ``primer`` of one compact cluster at the refs.

    Returns (new grouped entries, remapped, missing, unresolved, collapsed).
    """
    new: dict[str, list] = {}
    remapped, missing, unresolved, collapsed = [], [], [], 0
    role = "file" if key == "files" else "primer"
    for co, entries in cl[key].items():
        rr = repos.get(co)
        seen: set[str] = set()
        out: list = []
        resolutions = [rr.resolve(e[0]) if rr else None for e in entries]
        shas = [rr.tree[r["path"]][2] for r in resolutions if r and r["status"] != "missing"] if rr else []
        sizes = rr.sizes(shas) if rr else {}
        for e, res in zip(entries, resolutions):
            flags = _flags_of(e)
            if rr is None:
                unresolved.append({"checkout": co, "path": e[0], "role": role})
                out.append([e[0], e[1], *dict.fromkeys(flags + ["U"])])
                continue
            if res["status"] == "missing":
                m = {"checkout": co, "path": e[0], "role": role, "reason": res["reason"]}
                if res.get("candidates"):
                    m["candidates"] = res["candidates"]
                missing.append(m)
                continue
            path = res["path"]
            if res["status"] == "remapped":
                remapped.append({"checkout": co, "from": e[0], "to": path, "rule": res["rule"], "role": role})
            if path in seen:
                collapsed += 1
                continue
            seen.add(path)
            flags = [f for f in flags if f != "L"]
            if "D" not in flags and is_ledger_path(path):
                flags.insert(0, "L")
            out.append([path, sizes[rr.tree[path][2]], *flags])
        if out:
            new[co] = out
    return new, remapped, missing, unresolved, collapsed


def _tokens(grouped: dict) -> int:
    return sum(e[1] for entries in grouped.values() for e in entries if "D" not in e[2:]) // 4


def remap_cluster(cl: dict, repos: dict[str, RefRepo | None]) -> dict:
    """Master-table v2 form of one compact v1 cluster (see ``build_v2``)."""
    r = {k: v for k, v in cl.items() if k not in (
        "repo_head", "moved", "stale", "warnings", "missing", "shared_files", "merge_candidate",
        "split_proposal", "generated_files")}
    nfiles_v1 = sum(len(v) for v in cl["files"].values())
    files, remapped, missing, unresolved, collapsed = _remap_entries(cl, "files", repos)
    primer, p_remapped, p_missing, p_unresolved, _ = _remap_entries(cl, "primer", repos)
    derived = any("D" in e[2:] for v in files.values() for e in v)
    r["files"], r["primer"] = files, primer
    r["remapped"], r["missing_at_ref"] = remapped + p_remapped, missing + p_missing
    r["unresolved_checkouts"] = sorted({u["checkout"] for u in unresolved + p_unresolved})
    r["collapsed_duplicates"] = collapsed
    r["est_tokens_v1"], r["est_review_tokens_v1"] = cl["est_tokens"], cl["est_review_tokens"]
    r["status_v1"], r["tier_v1"] = cl["status"], cl["tier"]
    if not derived:  # a derived excerpt keeps the pass's estimate, as in v1
        r["est_tokens"] = _tokens(files)
    r["primer_tokens"] = _tokens(primer)
    r["est_tokens_with_primer"] = r["est_tokens"] + r["primer_tokens"]
    led = [e for v in files.values() for e in v if "L" in e[2:]]
    r["exclude_ledgers"] = {"count": len(led), "est_tokens": sum(e[1] for e in led) // 4}
    r["est_review_tokens"] = max(r["est_tokens"] - r["exclude_ledgers"]["est_tokens"], 0)
    r["generated_files"] = [e[0] for v in files.values() for e in v if GENERATED_RE.search(e[0])]
    used = sorted(set(cl["files"]) | set(cl["primer"]))
    r["resolved_at"] = [{"repo": co, "ref": repos[co].ref, "commit": repos[co].commit, "date": repos[co].date}
                        for co in used if repos.get(co)]
    nfiles = sum(len(v) for v in files.values())
    lost = len(missing)
    reasons = []
    if missing:
        reasons.append(f"{lost} of {nfiles_v1} listed files have no match at the ref")
    if p_missing:
        reasons.append(f"{len(p_missing)} primer files have no match at the ref")
    if r["unresolved_checkouts"]:
        reasons.append("no mainline ref for " + ", ".join(r["unresolved_checkouts"]) + " (v1 sizes kept)")
    r["needs_attention"] = bool(reasons)
    r["attention_reasons"] = reasons
    r["blocked_reason"] = None
    if nfiles_v1 and (nfiles == 0 or lost / nfiles_v1 > 0.5):
        r["status"] = "blocked"
        r["tier"] = "S"  # the v1 convention: a blocked cluster is tier S
        r["blocked_reason"] = (f"resolves empty at the ref ({lost} of {nfiles_v1} files missing)" if nfiles == 0
                               else f"loses {lost} of {nfiles_v1} files at the ref (more than half)")
        r["skip_reason"] = "blocked: " + r["blocked_reason"]
    return r


def reflag_sizes(clusters: list[dict], v1_by_name: dict[str, dict]) -> None:
    """Re-derive the v1 size flags, split proposals and merge candidates from the v2 sizes."""
    for r in clusters:
        v1 = v1_by_name[r["name"]]
        keep = [f for f in r["flags"] if not f.startswith(SIZE_FLAG_PREFIXES)]
        flags: list[str] = []
        est = r["est_review_tokens"]
        paths = [e[0] for v in r["files"].values() for e in v if "L" not in e[2:]]
        r.pop("split_proposal", None)
        r.pop("merge_candidate", None)
        if r["tier"] != "S":
            if est > MAX_TOK:
                flags.append("oversize")
                if len(paths) == 1:
                    flags.append("single-document: the spec itself is too large for one reviewer; "
                                 "needs a section-level splitter or is a finding about the spec")
                else:
                    r["split_proposal"] = split_proposal(
                        [{"exists": True, "path": e[0], "bytes": e[1]} for v in r["files"].values()
                         for e in v if "L" not in e[2:]], r["name"])
            elif est < MIN_TOK:
                flags.append("undersize")
            for v in r["files"].values():
                for e in v:
                    if e[1] // 4 > MAX_TOK and "L" not in e[2:] and "D" not in e[2:]:
                        flags.append(f"oversize-file: {e[0]} is {e[1] // 4 // 1000}K tokens on its own")
        elif r["est_tokens"] > MAX_TOK:
            flags.append("oversize")
        r["flags"] = keep + flags
        v1_size = {f.split(":")[0] for f in v1["flags"] if f.startswith(SIZE_FLAG_PREFIXES)}
        now = {f.split(":")[0] for f in flags}
        r["flag_changes"] = sorted([f"+{x}" for x in now - v1_size] + [f"-{x}" for x in v1_size - now])
    live = [o for o in clusters if o["tier"] != "S"]
    for r in clusters:
        if r["tier"] != "S" and r["est_review_tokens"] < MIN_TOK:
            cands = [o for o in live if o["name"] != r["name"] and o["wave"] == r["wave"]
                     and o["est_review_tokens"] + r["est_review_tokens"] <= MAX_TOK]
            cands.sort(key=lambda o: (o["name"] not in r["seams"] and r["name"] not in o["seams"],
                                      o["est_review_tokens"], o["name"]))
            r["merge_candidate"] = cands[0]["name"] if cands else None
    for r in clusters:
        v1 = v1_by_name[r["name"]]
        if r["tier"] != "S" and r["est_review_tokens"] < MIN_TOK and "merge_candidate" not in v1:
            r["flag_changes"].append("+merge_candidate")
        if "split_proposal" in r and "split_proposal" not in v1:
            r["flag_changes"].append("+split_proposal")
        r["flag_changes"] = sorted(set(r["flag_changes"]))


def shared_files_v2(clusters: list[dict]) -> None:
    owners: dict[tuple[str, str], set[str]] = defaultdict(set)
    for r in clusters:
        for co, v in r["files"].items():
            for e in v:
                owners[(co, e[0])].add(r["name"])
    shared: dict[str, dict[str, list[str]]] = defaultdict(lambda: defaultdict(list))
    for (co, p), names in owners.items():
        for a in names:
            for b2 in names:
                if a != b2:
                    shared[a][b2].append(p)
    for r in clusters:
        r["shared_files"] = [{"with": w, "count": len(p), "files": sorted(p)} for w, p in sorted(shared[r["name"]].items())]


def coverage_v2(clusters: list[dict], repos: dict[str, RefRepo | None]) -> list[dict]:
    """Spec files at each ref that no cluster (live or skipped) lists, and what mainline gained."""
    listed: set[tuple[str, str]] = set()
    for r in clusters:
        for key in ("files", "primer"):
            for co, v in r[key].items():
                listed.update((co, e[0]) for e in v)
    rows = []
    for co in sorted(repos):
        rr = repos[co]
        if rr is None:
            continue
        docs = [p for p in rr.tree if p.endswith(SPEC_EXT) and rr.is_regular(p)]
        head = rr.head_paths()
        un = [p for p in docs if (co, p) not in listed]
        sizes = rr.sizes([rr.tree[p][2] for p in un])
        cats: Counter = Counter()
        toks: Counter = Counter()
        spec_like = []
        for p in un:
            t = sizes.get(rr.tree[p][2], 0) // 4
            c = classify_file(p)
            cats[c] += 1
            toks[c] += t
            if c == "spec-like":
                spec_like.append((t, p, p not in head))
        spec_like.sort(key=lambda x: (-x[0], x[1]))
        rows.append({
            "checkout": co, "ref": rr.ref, "commit": rr.commit, "docs_at_ref": len(docs),
            "listed_in_clusters": len(docs) - len(un), "uncovered": dict(sorted(cats.items())),
            "uncovered_tokens": dict(sorted(toks.items())),
            "uncovered_spec_like_files": cats.get("spec-like", 0),
            "uncovered_spec_like_tokens": toks.get("spec-like", 0),
            "uncovered_spec_like_not_in_operator_head": sum(1 for _, _, new in spec_like if new),
            "largest_uncovered_spec_like": [{"path": p, "est_tokens": t, "gained_vs_operator_head": new}
                                            for t, p, new in spec_like[:15]]})
    rows.sort(key=lambda r: (-r["uncovered_spec_like_tokens"], r["checkout"]))
    return rows


def open_repos(table: dict, refs: dict[str, str], root_of=None) -> tuple[dict[str, RefRepo | None], dict[str, str]]:
    """RefRepo (or None when no ref was given) for every checkout the table lists or refs name."""
    root_of = root_of or untilde
    cos = set(refs)
    for c in table["clusters"]:
        cos |= set(c["files"]) | set(c["primer"])
    repos: dict[str, RefRepo | None] = {}
    errors: dict[str, str] = {}
    for co in sorted(cos):
        if co not in refs:
            repos[co] = None
            continue
        try:
            repos[co] = RefRepo(root_of(co), refs[co])
        except (RefError, OSError, subprocess.SubprocessError) as e:
            repos[co] = None
            errors[co] = str(e)
    return repos, errors


def build_v2(table: dict, refs: dict[str, str], root_of=None) -> dict:
    """The mainline-resolved table from the compact v1 ``table`` (master-table.json)."""
    repos, errors = open_repos(table, refs, root_of)
    v1_by_name = {c["name"]: c for c in table["clusters"]}
    clusters = [remap_cluster(c, repos) for c in table["clusters"]]
    reflag_sizes(clusters, v1_by_name)
    shared_files_v2(clusters)
    order = {w: i for i, w in enumerate(table["waves"])}
    clusters.sort(key=lambda r: (order[r["wave"]], r["tier"] == "S", r["name"]))
    ahead = {co: a for co, rr in repos.items() if rr and (a := rr.local_ahead())}
    t = {
        "schema": V2_SCHEMA,
        "derived_from": "master-table.json (schema spec-review-master-table/1), every listed file re-resolved at "
                        "the mainline ref of its repository",
        "token_estimator": table["token_estimator"].replace("existing files", "files at the ref"),
        "size_rule": table["size_rule"], "waves": table["waves"], "first_waves": table["first_waves"],
        "pilots": table["pilots"],
        "file_format": (table["file_format"] + "; U = unresolved (no ref given: v1 size kept, not read at a ref). "
                        "Paths are those at the ref; remapped lists old to new."),
        "refs": {co: ({"ref": rr.ref, "commit": rr.commit, "date": rr.date} if rr else None)
                 for co, rr in sorted(repos.items())},
        "ref_errors": errors,
        "local_commits_not_on_origin": dict(sorted(ahead.items())),
        "clusters": clusters,
    }
    t["totals"] = totals(clusters)
    t["totals_v1"] = table["totals"]
    t["coverage"] = coverage_v2(clusters, repos)
    t["rename_scan_notes"] = {co: rr.rename_scan_note for co, rr in repos.items() if rr and rr.rename_scan_note}
    return t


def v2_summary(t: dict, v1: dict) -> dict:
    """Numbers for the report: unchanged / remapped by rule / blocked / flags / token totals."""
    cl = t["clusters"]
    rules: Counter = Counter()
    clusters_by_rule: Counter = Counter()
    for r in cl:
        for rule in {m["rule"] for m in r["remapped"]}:
            clusters_by_rule[rule] += 1
        rules.update(m["rule"] for m in r["remapped"])
    unchanged = [r for r in cl if not r["remapped"] and not r["missing_at_ref"]
                 and not r["unresolved_checkouts"] and r["est_tokens"] == r["est_tokens_v1"]]
    fully_unresolved = [r for r in cl if r["unresolved_checkouts"] and not r["resolved_at"]]
    # Ranked by the change of the REVIEW size (ledgers excluded, decision D2): a
    # multi-megabyte ledger that grew says little about the reviewer's load.
    delta = lambda r: abs(r["est_review_tokens"] - r["est_review_tokens_v1"])  # noqa: E731
    return {
        "clusters": len(cl),
        "unchanged": len(unchanged),
        "changed_size_only": sum(1 for r in cl if not r["remapped"] and not r["missing_at_ref"]
                                 and not r["unresolved_checkouts"] and r["est_tokens"] != r["est_tokens_v1"]),
        "with_remapped": sum(1 for r in cl if r["remapped"]),
        "remapped_paths_by_rule": dict(rules), "clusters_by_rule": dict(clusters_by_rule),
        "missing_paths": sum(len(r["missing_at_ref"]) for r in cl),
        "clusters_with_missing": sum(1 for r in cl if r["missing_at_ref"]),
        "ambiguous_paths": sum(1 for r in cl for m in r["missing_at_ref"] if m.get("candidates")),
        "blocked": [r["name"] for r in cl if r["status"] == "blocked"],
        "blocked_new": [r["name"] for r in cl if r["status"] == "blocked" and r["status_v1"] != "blocked"],
        "needs_attention": sum(1 for r in cl if r["needs_attention"]),
        "needs_attention_missing": sum(1 for r in cl if r["missing_at_ref"] or any(
            "primer files" in x for x in r["attention_reasons"])),
        "needs_attention_no_ref_only": sum(1 for r in cl if r["needs_attention"] and not r["missing_at_ref"]
                                           and not any("primer files" in x for x in r["attention_reasons"])),
        "unresolved_clusters_all_repos": [r["name"] for r in fully_unresolved],
        "unresolved_clusters_some_repos": sum(1 for r in cl if r["unresolved_checkouts"]),
        "new_undersize": [r["name"] for r in cl if "+undersize" in r["flag_changes"]],
        "new_oversize": [r["name"] for r in cl if "+oversize" in r["flag_changes"]],
        "left_undersize": [r["name"] for r in cl if "-undersize" in r["flag_changes"]],
        "left_oversize": [r["name"] for r in cl if "-oversize" in r["flag_changes"]],
        "new_merge_candidates": [r["name"] for r in cl if "+merge_candidate" in r["flag_changes"]],
        "new_split_proposals": [r["name"] for r in cl if "+split_proposal" in r["flag_changes"]],
        "tokens_before": sum(r["est_tokens_v1"] for r in cl),
        "tokens_after": sum(r["est_tokens"] for r in cl),
        "review_tokens_before_non_skipped": v1["totals"]["est_review_tokens_non_skipped"],
        "review_tokens_after_non_skipped": t["totals"]["est_review_tokens_non_skipped"],
        "most_changed": [r["name"] for r in sorted(cl, key=lambda r: (-delta(r), r["name"]))[:20]],
    }


def render_v2_md(t: dict, summary: dict) -> str:
    cl = t["clusters"]
    L = ["<!-- cspell:disable -->", "", "# Master cluster table v2 (mainline refs)", "",
         "Generated by `tools/build_master_table.py --mainline`; do not edit by hand. "
         "`master-table-v2.json` is the machine-readable form. Every listed file was re-read at the mainline "
         "ref of its repository (read-only `git ls-tree` and `git cat-file`); `master-table.md` stays as the "
         "operator-checkout view.", "",
         f"- Clusters: {summary['clusters']}; unchanged {summary['unchanged']}; "
         f"estimated tokens {summary['tokens_before']:,} before, {summary['tokens_after']:,} after.",
         f"- Remapped paths by rule: {summary['remapped_paths_by_rule']}; missing at the ref: "
         f"{summary['missing_paths']} paths in {summary['clusters_with_missing']} clusters; "
         f"blocked: {len(summary['blocked'])}.", "",
         "## Refs read", ""]
    L += md_table(["Checkout", "Ref", "Commit", "Commit date"],
                  [[code(co), code(v["ref"]), code(v["commit"][:9]), v["date"][:10]]
                   for co, v in t["refs"].items() if v], "llll")
    none = [co for co, v in t["refs"].items() if not v]
    L += ["", f"Checkouts with no mainline ref given ({len(none)}; their files keep v1 sizes, flag `U`): "
          + ", ".join(code(c) for c in none) + ".", "", "## Clusters", ""]
    rows = []
    for r in cl:
        rows.append([code(r["name"]), r["tier"], r["status"], str(r["est_tokens_v1"]), str(r["est_tokens"]),
                     str(len(r["remapped"])), str(len(r["missing_at_ref"])),
                     "yes" if r["needs_attention"] else "", ", ".join(r["flag_changes"])])
    L += md_table(["Cluster", "Tier", "Status", "Tokens v1", "Tokens v2", "Remapped", "Missing",
                   "Attention", "Flag changes"], rows, "lllrrrrll")
    L += ["", "## Coverage at the refs: spec files in no cluster", ""]
    L += md_table(["Checkout", "Docs at ref", "In clusters", "Uncovered spec-like", "Tokens",
                   "Of those not in operator HEAD"],
                  [[code(c["checkout"]), str(c["docs_at_ref"]), str(c["listed_in_clusters"]),
                    str(c["uncovered_spec_like_files"]), str(c["uncovered_spec_like_tokens"]),
                    str(c["uncovered_spec_like_not_in_operator_head"])] for c in t["coverage"]], "lrrrrr")
    for c in t["coverage"][:8]:
        L += ["", f"### {c['checkout']}: 15 largest uncovered spec-like files", ""]
        L += md_table(["Path", "Tokens", "Gained vs operator HEAD"],
                      [[code(x["path"]), str(x["est_tokens"]), "yes" if x["gained_vs_operator_head"] else ""]
                       for x in c["largest_uncovered_spec_like"]], "lrl")
    return "\n".join(L).rstrip("\n") + "\n"


def render_report(t: dict, summary: dict) -> str:
    cl = {r["name"]: r for r in t["clusters"]}
    s = summary
    L = ["<!-- cspell:disable -->", "", "# Remap report: master table v2 against the mainline refs", "",
         "Generated by `tools/build_master_table.py --mainline`. Input: `master-table.json` (v1) and the refs file; "
         "output: `master-table-v2.json` and `master-table-v2.md`. Only read-only git commands touched the "
         "operator's checkouts.", "", "## Summary", ""]
    L += md_table(["Measure", "Value"], [
        ["Clusters", str(s["clusters"])],
        ["Unchanged (same files, same sizes, fully resolved)", str(s["unchanged"])],
        ["Size changed only (content differs at the ref)", str(s["changed_size_only"])],
        ["With at least one remapped path", str(s["with_remapped"])],
        ["Remapped paths, by rule", ", ".join(f"{k} {v}" for k, v in sorted(s["remapped_paths_by_rule"].items())) or "none"],
        ["Clusters with a remap, by rule", ", ".join(f"{k} {v}" for k, v in sorted(s["clusters_by_rule"].items())) or "none"],
        ["Missing paths (no match)", f"{s['missing_paths']} in {s['clusters_with_missing']} clusters"],
        ["Of those, ambiguous (candidates listed)", str(s["ambiguous_paths"])],
        ["Blocked", f"{len(s['blocked'])} ({len(s['blocked_new'])} newly)"],
        ["`needs_attention`", f"{s['needs_attention']} ({s['needs_attention_missing']} with paths missing at the ref, "
                              f"{s['needs_attention_no_ref_only']} only because a checkout has no ref)"],
        ["Clusters touching a checkout with no ref", str(s["unresolved_clusters_some_repos"])],
        ["New undersize (merge candidate)", str(len(s["new_undersize"]))],
        ["New oversize", str(len(s["new_oversize"]))],
        ["Left undersize / left oversize", f"{len(s['left_undersize'])} / {len(s['left_oversize'])}"],
        ["New merge candidates / new split proposals",
         f"{len(s['new_merge_candidates'])} / {len(s['new_split_proposals'])}"],
        ["Estimated tokens, all clusters, before", f"{s['tokens_before']:,}"],
        ["Estimated tokens, all clusters, after", f"{s['tokens_after']:,}"],
        ["Review tokens (non-skipped, ledgers excluded), before", f"{s['review_tokens_before_non_skipped']:,}"],
        ["Review tokens (non-skipped, ledgers excluded), after", f"{s['review_tokens_after_non_skipped']:,}"],
    ], "ll")
    L += ["", "Blocked clusters become tier S (the v1 convention for a blocked cluster); `tier_v1` keeps the "
          "old tier. Pilots among them: "
          + (", ".join(code(n) for n in s["blocked"] if cl[n]["tier_v1"] == "A") or "none") + ".", ""]

    def lst(title: str, names: list[str]) -> None:
        L.extend(["", f"### {title}", "", ", ".join(code(n) for n in names) if names else "none"])
    L += ["## Flags"]
    lst("Blocked", s["blocked"])
    lst("New undersize (merge candidates)", s["new_undersize"])
    lst("New oversize", s["new_oversize"])
    lst("Left undersize", s["left_undersize"])
    lst("Left oversize", s["left_oversize"])
    lst("New split proposals", s["new_split_proposals"])
    L += ["", "## Blocked: reasons", ""]
    L += md_table(["Cluster", "Tier v1", "Tokens v1", "Tokens v2", "Reason"],
                  [[code(n), cl[n]["tier_v1"], str(cl[n]["est_tokens_v1"]), str(cl[n]["est_tokens"]),
                    cl[n]["blocked_reason"]] for n in s["blocked"]], "llrrl") if s["blocked"] else ["none"]
    L += ["", "## The 20 most changed clusters (by absolute change of review tokens, ledgers excluded)", ""]
    L += md_table(["Cluster", "Tier", "Review v1", "Review v2", "Total v1", "Total v2", "Remapped", "Missing", "Status"],
                  [[code(n), cl[n]["tier"], str(cl[n]["est_review_tokens_v1"]), str(cl[n]["est_review_tokens"]),
                    str(cl[n]["est_tokens_v1"]), str(cl[n]["est_tokens"]),
                    str(len(cl[n]["remapped"])), str(len(cl[n]["missing_at_ref"])), cl[n]["status"]]
                   for n in s["most_changed"]], "llrrrrrrl")
    amb = [(n, m) for n, r in cl.items() for m in r["missing_at_ref"] if m.get("candidates")]
    L += ["", "## Ambiguous matches (not guessed)", ""]
    L += md_table(["Cluster", "Path", "Candidates"],
                  [[code(n), code(m["path"]), ", ".join(code(c) for c in m["candidates"][:5])
                    + (" ..." if len(m["candidates"]) > 5 else "")] for n, m in amb], "lll") if amb else ["none"]
    reasons: Counter = Counter()
    for r in cl.values():
        for m in r["missing_at_ref"]:
            reasons[re.sub(r"\(last changed in [0-9a-f]+\)", "", m["reason"]).split(";")[0].strip()] += 1
    L += ["", "## Missing paths by reason", ""]
    L += md_table(["Reason", "Paths"], [[k_, str(v)] for k_, v in reasons.most_common()], "lr") if reasons else ["none"]
    na = [r for r in cl.values() if r["needs_attention"]]
    L += ["", f"## `needs_attention` clusters ({len(na)})", ""]
    L += md_table(["Cluster", "Reasons"], [[code(r["name"]), "; ".join(r["attention_reasons"])] for r in na], "ll") \
        if na else ["none"]
    none = [co for co, v in t["refs"].items() if not v]
    L += ["", "## Checkouts with no ref", "",
          "No mainline ref was supplied, so v1 sizes and paths are kept for these (flag `U`) and nothing is "
          "guessed from `origin/HEAD`: " + (", ".join(code(c) for c in none) if none else "none") + ".",
          ""]
    if t["ref_errors"]:
        L += ["Refs that could not be read: " + "; ".join(f"{code(c)}: {e}" for c, e in t["ref_errors"].items()), ""]
    L += ["## Local commits not on origin", "",
          "The operator's local mainline branch has commits the ref does not contain (`git rev-list --count "
          "<ref>..<local branch>`). Files that exist only there are reported as missing.", ""]
    adv = [(co, a) for co, a in t["local_commits_not_on_origin"].items() if a["ahead"]]
    L += md_table(["Checkout", "Local branch", "Ref", "Ahead of ref", "Behind ref"],
                  [[code(co), code(a["branch"]), code(a["ref"]), str(a["ahead"]), str(a["behind"])]
                   for co, a in sorted(adv, key=lambda x: -x[1]["ahead"])], "lllrr") if adv else ["none"]
    L += ["", "## Coverage: spec files at the refs in no cluster", ""]
    L += md_table(["Checkout", "Docs at ref", "In clusters", "Uncovered spec-like", "Tokens", "Not in operator HEAD"],
                  [[code(c["checkout"]), str(c["docs_at_ref"]), str(c["listed_in_clusters"]),
                    str(c["uncovered_spec_like_files"]), str(c["uncovered_spec_like_tokens"]),
                    str(c["uncovered_spec_like_not_in_operator_head"])] for c in t["coverage"]], "lrrrrr")
    L += ["", "The 15 largest uncovered spec-like files per checkout are in `master-table-v2.json` "
          "(`coverage`) and, for the eight checkouts with most uncovered tokens, in `master-table-v2.md`.", ""]
    return "\n".join(L).rstrip("\n") + "\n"


def write_v2(refs: dict[str, str], v1_path: Path | None = None, out_dir: Path | None = None,
             report_path: Path | None = None) -> dict:
    v1 = json.loads((v1_path or DATA / "master-table.json").read_text())
    t = build_v2(v1, refs)
    s = v2_summary(t, v1)
    out_dir = out_dir or DATA
    (out_dir / "master-table-v2.json").write_text(dump_json(t) + "\n")
    (out_dir / "master-table-v2.md").write_text(render_v2_md(t, s))
    rp = report_path or DATA / "experiment" / "remap-report.md"
    rp.write_text(render_report(t, s))
    return s


def main(argv: list[str] | None = None) -> int:
    import argparse
    p = argparse.ArgumentParser(description="Build the spec-review master table (v1 from the checkouts, "
                                            "v2 from the mainline refs).")
    p.add_argument("--mainline", type=Path, metavar="REFS.json",
                   help="build master-table-v2 from this checkout-to-ref map instead of v1")
    p.add_argument("--ref", action="append", default=[], metavar="CHECKOUT=REF",
                   help="add or override one ref (with --mainline)")
    args = p.parse_args(argv)
    if args.mainline is None:
        write()
        print("wrote", DATA / "master-table.json", "and", DATA / "master-table.md", file=sys.stderr)
        return 0
    refs = json.loads(args.mainline.read_text())
    for kv in args.ref:
        co, _, ref = kv.partition("=")
        if not co or not ref:
            p.error(f"--ref expects CHECKOUT=REF, got {kv!r}")
        refs[co] = ref
    s = write_v2(refs)
    print(json.dumps(s, indent=1), file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
