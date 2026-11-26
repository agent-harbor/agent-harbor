#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Re-verify a VUC-R4 export (r4_bench.py run): the verification
vuc_r4_answer_model_fallback.

    python3 check_r4_results.py results/2026-11-25-m4-r4-fallback.json

The bench grades itself; this checker does not trust that grading, and it
calls no model. It checks that:
- the schema is the bench's, the host m4, and the threshold the
  pre-registered one;
- the corpus is the committed one: the manifest of the export's prompt
  revision (`prompt_revision`; an export without one is revision 3, the
  first run's, corpus/r4-manifest.json) matches r4_corpus.py (answers, keys,
  read-backs, prompt and its hash, scoring, threshold), its corpus and
  prompt hashes are the ones the export records, the prompt hash is also
  fallback.py's for that revision now, and the same manifest file is in the
  pre-registration commit the export names (git show);
- every held-out answer is a row, once, in corpus order, with the corpus's
  text, read-back and key, and R3's parser leaves each one unmatched (so
  the fallback, not a pattern, answered it);
- each row's decision re-decodes from the model's stored raw reply with
  fallback.decode (a row without a reply must be an endpoint failure, kind
  "ask"), and its verdicts re-score with the pre-registered rules;
- each latency is a positive number no smaller than the server's own
  prompt and generation time for that call;
- the summary and its threshold verdict equal a recomputation, and the
  markdown beside the JSON states the same verdict.

Exit 0: valid and the threshold met (PASS); 2: valid, not met (FAIL);
1: invalid (one FAIL line per problem).

Standard library only.
"""

from __future__ import annotations

import hashlib
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import r4_bench as bench  # noqa: E402  (the pre-registered scoring rules, reused)
import r4_corpus as corpus  # noqa: E402

F = bench.F
A = bench.A
INVALID, PASS, FAIL = 1, 0, 2


def export_revision(export: dict) -> str:
    """The export's prompt revision; the first run's export predates the field."""
    return export.get("prompt_revision", "rev3")


def committed_manifest_sha(commit: str, revision: str = F.CURRENT) -> str | None:
    """sha256 of the revision's manifest as committed in `commit` (None: not there)."""
    return bench.committed_file_sha(commit, corpus.manifest_repo_path(revision))


def row_problems(row: dict, item: dict) -> list[str]:
    rid = item["id"]
    problems = []
    for field, want in (("answer", item["text"]), ("readback", item["readback"]), ("key", item["key"])):
        if row.get(field) != want:
            problems.append(f"{rid}: {field} differs from the corpus")
    if problems:
        return problems
    rb = corpus.READBACKS[item["readback"]]
    if not isinstance(corpus.r3_parse(item), A.NoMatch):
        problems.append(f"{rid}: R3's patterns match it; the fallback would not have run")
    if row.get("raw") is None:
        if row.get("kind") != "ask" or not str(row.get("reason", "")).startswith("endpoint:") or row.get("out") != "":
            problems.append(f"{rid}: no stored reply, but the decision is not an endpoint failure's 'ask'")
    else:
        kind, out, reason = F.decode(row["raw"], row.get("finish_reason"), rb)
        for field, want in (("kind", kind), ("out", out), ("reason", reason)):
            if row.get(field) != want:
                problems.append(f"{rid}: stored {field} {row.get(field)!r} != re-decoded {want!r}")
    fresh = bench.score_row(item, row.get("kind"), row.get("out", ""))
    for field, want in fresh.items():
        if row.get(field) != want:
            problems.append(f"{rid}: stored {field} {row.get(field)!r} != re-scored {want!r}")
    secs = row.get("secs")
    if not isinstance(secs, (int, float)) or isinstance(secs, bool) or secs <= 0:
        problems.append(f"{rid}: latency {secs!r} is not a positive number")
    else:
        t = row.get("timings") or {}
        server_s = ((t.get("prompt_ms") or 0) + (t.get("predicted_ms") or 0)) / 1000
        if secs + 0.005 < server_s:
            problems.append(f"{rid}: latency {secs} s is less than the server's own {server_s:.3f} s")
    return problems


def problems_of(export: dict, manifest: dict, manifest_sha: str, committed_sha=None) -> list[str]:
    """Every way `export` fails to recompute. `manifest` is the export's
    revision's manifest and `manifest_sha` the sha256 of that file on disk;
    `committed_sha(commit, revision)` gives that of the revision's manifest in
    a commit (default: committed_manifest_sha, git show)."""
    committed_sha = committed_sha or committed_manifest_sha
    problems: list[str] = []
    revision = export_revision(export)
    if revision not in corpus.MANIFESTS:
        return [f"unknown prompt revision {revision!r}"]
    if "manifest" in export and export["manifest"] != corpus.manifest_repo_path(revision):
        problems.append(f"the export names the manifest {export['manifest']!r}, not {revision}'s")
    if export.get("schema") != bench.EXPORT_SCHEMA:
        problems.append(f"schema {export.get('schema')!r} is not {bench.EXPORT_SCHEMA}")
    if export.get("host") != bench.HOST:
        problems.append(f"host {export.get('host')!r} is not {bench.HOST}")
    if export.get("threshold") != corpus.THRESHOLD or manifest.get("threshold") != corpus.THRESHOLD:
        problems.append(f"threshold {export.get('threshold')} is not the pre-registered {corpus.THRESHOLD}")
    problems += [f"manifest: {p}" for p in corpus.manifest_problems(manifest, revision)]
    if export.get("corpus_sha256") != manifest.get("corpus_sha256"):
        problems.append("the export's corpus hash is not the manifest's")
    if (export.get("prompt_sha256") != manifest.get("prompt_sha256")
            or manifest.get("prompt_sha256") != F.prompt_sha256(revision)):
        problems.append("the export's prompt hash is not the manifest's and fallback.py's")
    commit = export.get("prereg_commit")
    if not commit or committed_sha(commit, revision) != manifest_sha:
        problems.append(f"the manifest is not the one in the pre-registration commit {commit!r}")
    items = corpus.items()
    rows = export.get("rows", [])
    if [r.get("id") for r in rows] != [i["id"] for i in items]:
        problems.append("the rows are not the held-out answers, once each, in corpus order")
    else:
        for row, item in zip(rows, items):
            problems += row_problems(row, item)
    if not problems and bench.summarize(rows) != export.get("summary"):
        problems.append(f"summary {export.get('summary')} != recomputed {bench.summarize(rows)}")
    return problems


def markdown_problem(json_path: Path, export: dict) -> str | None:
    md = json_path.with_suffix(".md")
    try:
        text = md.read_text()
    except OSError:
        return f"no markdown beside the export ({md.name})"
    verdict = "PASS" if export["summary"]["meets_threshold"] else "FAIL"
    if f"**{verdict}** against the pre-registered threshold" not in text:
        return f"{md.name} does not state the verdict {verdict}"
    return None


def main(argv: list[str] | None = None) -> int:
    argv = sys.argv[1:] if argv is None else argv
    if len(argv) != 1:
        print("usage: check_r4_results.py <export.json>", file=sys.stderr)
        return INVALID
    path = Path(argv[0])
    try:
        export = json.loads(path.read_text())
        revision = export_revision(export) if isinstance(export, dict) else None
        if revision not in corpus.MANIFESTS:
            print(f"FAIL: unknown prompt revision {revision!r}")
            return INVALID
        manifest_bytes = corpus.manifest_path(revision).read_bytes()
        manifest = json.loads(manifest_bytes)
    except (OSError, ValueError) as e:
        print(f"FAIL: cannot read: {e}")
        return INVALID
    problems = problems_of(export, manifest, hashlib.sha256(manifest_bytes).hexdigest())
    if not problems:
        p = markdown_problem(path, export)
        problems += [p] if p else []
    for p in problems:
        print(f"FAIL: {p}")
    if problems:
        print(f"{len(problems)} problem(s)")
        return INVALID
    s = export["summary"]
    verdict = "PASS" if s["meets_threshold"] else "FAIL"
    print(f"{path}: recomputes; right {s['right']}/{s['answers']} ({s['share_right']:.1%}), asked {s['asked']} "
          f"({s['share_asked']:.1%}), wrong commits {s['wrong_commits']}, latency p90 {s['latency_s']['p90']} s; "
          f"threshold {verdict}")
    return PASS if s["meets_threshold"] else FAIL


if __name__ == "__main__":
    raise SystemExit(main())
