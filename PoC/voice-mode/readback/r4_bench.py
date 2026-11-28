#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-R4's bench: the model fallback (fallback.py) on the held-out answers
(r4_corpus.py), against gpu-server-001's llama.cpp, from m4.

    python3 r4_bench.py dev [--ids r4d001,r4d003]   # development: dev answers only, budgeted
    python3 r4_bench.py run --prereg-commit <sha> --export results/<date>-m4-r4-fallback

`dev` sends only development answers, at most 5 calls per prompt revision
(the prompt's sha256) and at most 4 revisions (3, and the 4th the operator
approved on 2026-11-26, R4-1 (a)), counted in a ledger under
~/vuc-work.noindex/r4b/ (VUC_R4_WORK moves it) together with the first
three revisions' ledger in ~/vuc-work.noindex/r4/ (read only); it refuses a
call over budget.

Both modes use fallback.CURRENT, prompt revision 4 (fallback.py).

`run` is the measured run. It refuses (exit 1) unless the gpu-server-001 lock
(~/vuc-work.noindex/gpu1-lock) is held by track r4b, the revision's manifest
matches the code (corpus, keys, prompt hash), and the pre-registration
commit holds that same manifest. It sends one unscored warm-up call, then each held-out answer
once, in corpus order; checks that R3's parser leaves each unmatched (the
fallback runs only then); stores the model's raw reply and the call's wall
time; scores with the pre-registered rules; and writes <stem>.json and
<stem>.md. Exit 0: the threshold is met; 2: not met.

Standard library only.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import statistics
import subprocess
import sys
import time
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent / "latency"))
sys.path.insert(0, str(HERE.parent / "brief"))

import answers as A  # noqa: E402
import fallback as F  # noqa: E402
import r4_corpus as corpus  # noqa: E402
import vuc_t1_bench as t1  # noqa: E402  (pct: the quantile method every VUC bench reports)

EXPORT_SCHEMA = "voice-poc.vuc-r4.fallback.v1"
WORK = Path(os.environ.get("VUC_R4_WORK", Path.home() / "vuc-work.noindex/r4b"))
DEV_LEDGER = WORK / "dev-calls.jsonl"
# The first three revisions' ledger (VUC-R4's first run): counted, never written.
PRIOR_DEV_LEDGERS = [Path.home() / "vuc-work.noindex/r4/dev-calls.jsonl"]
DEV_CALLS_PER_REVISION = 5
DEV_REVISIONS = 4  # 3 pre-registered, and the 4th approved 2026-11-26 by Zahary Karadjov (R4-1 (a))
LOCK = Path.home() / "vuc-work.noindex/gpu1-lock"
LOCK_OWNER = Path.home() / "vuc-work.noindex/gpu1-lock.owner"
TRACK = "r4b"
HOST = "m4"


# --------------------------------------------------------------------------
# scoring (pre-registered in r4_corpus.py; the checker re-applies these)
# --------------------------------------------------------------------------


def interpreted_right(key: dict, kind: str, text: str) -> bool:
    if kind != key["kind"]:
        return False
    if kind == "correction":
        return A.alnum_key(text) in {A.alnum_key(t) for t in key["texts"]}
    return True


def score_row(item: dict, kind: str, text: str) -> dict:
    """The verdicts on one fallback decision."""
    return {"right": interpreted_right(item["key"], kind, text), "asked": kind == "ask",
            "wrong_commit": kind == "confirm" and item["key"]["kind"] != "confirm"}


def pct(vals: list[float], q: float) -> float | None:
    return round(t1.pct(sorted(vals), q), 4) if vals else None


def summarize(rows: list[dict], threshold: dict = corpus.THRESHOLD) -> dict:
    n = len(rows)
    right = sum(r["right"] for r in rows)
    asked = sum(r["asked"] for r in rows)
    wrong_commits = sum(r["wrong_commit"] for r in rows)
    secs = [r["secs"] for r in rows]
    by_key: dict = {}
    for r in rows:
        d = by_key.setdefault(r["key"]["kind"], {"n": 0, "right": 0, "asked": 0, "decided": {}})
        d["n"] += 1
        d["right"] += r["right"]
        d["asked"] += r["asked"]
        d["decided"][r["kind"]] = d["decided"].get(r["kind"], 0) + 1
    share_right = round(right / n, 4) if n else None
    share_asked = round(asked / n, 4) if n else None
    lat = {"median": round(statistics.median(secs), 4) if secs else None, "p10": pct(secs, 0.1),
           "p90": pct(secs, 0.9), "max": round(max(secs), 4) if secs else None}
    checks = {
        "right": share_right is not None and share_right >= threshold["right_min"],
        "asked": share_asked is not None and share_asked <= threshold["asked_max"],
        "wrong_commits": wrong_commits <= threshold["wrong_commits_max"],
        "latency_p90": lat["p90"] is not None and lat["p90"] <= threshold["latency_p90_max_s"],
    }
    return {"answers": n, "right": right, "share_right": share_right, "asked": asked, "share_asked": share_asked,
            "wrong_commits": wrong_commits, "latency_s": lat, "by_key": by_key, "checks": checks,
            "meets_threshold": n > 0 and all(checks.values())}


def row_from_call(item: dict, it: F.Interpretation) -> dict:
    d = it.to_dict()
    return {"id": item["id"], "readback": item["readback"], "answer": item["text"], "key": item["key"],
            "kind": d["kind"], "out": d["text"], "reason": d["reason"], "raw": d["raw"],
            "finish_reason": d["finish_reason"], "secs": d["secs"], "timings": d["timings"], **score_row(item, it.kind, it.text)}


# --------------------------------------------------------------------------
# guards
# --------------------------------------------------------------------------


def lock_problem() -> str | None:
    if not LOCK.is_dir():
        return f"the gpu-server-001 lock {LOCK} is not held"
    try:
        owner = LOCK_OWNER.read_text()
    except OSError:
        return f"{LOCK_OWNER} is missing"
    if not owner.strip().startswith(TRACK + " "):
        return f"the gpu-server-001 lock is held by '{owner.strip()}', not {TRACK}"
    return None


def committed_file_sha(commit: str, repo_path: str) -> str | None:
    try:
        r = subprocess.run(["git", "-C", str(HERE), "show", f"{commit}:{repo_path}"], capture_output=True, timeout=30)
    except (OSError, subprocess.TimeoutExpired):
        return None
    return hashlib.sha256(r.stdout).hexdigest() if r.returncode == 0 else None


def prereg_problems(commit: str) -> list[str]:
    problems = corpus.manifest_problems(corpus.load_manifest())
    on_disk = hashlib.sha256(corpus.MANIFEST.read_bytes()).hexdigest()
    committed = committed_file_sha(commit, corpus.MANIFEST_REPO_PATH)
    if committed != on_disk:
        problems.append(f"the manifest is not the one in the pre-registration commit {commit}")
    return problems


def load() -> list[float]:
    return [round(x, 2) for x in os.getloadavg()]


# --------------------------------------------------------------------------
# development calls (budgeted)
# --------------------------------------------------------------------------


def dev_ledger() -> list[dict]:
    """Every development call so far: the prior ledgers' and this one's."""
    entries = []
    for path in [*PRIOR_DEV_LEDGERS, DEV_LEDGER]:
        try:
            entries += [json.loads(line) for line in path.read_text().splitlines() if line.strip()]
        except OSError:
            continue
    return entries


def dev_budget_problem(ledger: list[dict], prompt_sha: str, wanted: int) -> str | None:
    revisions = list(dict.fromkeys(e["prompt_sha256"] for e in ledger))
    if prompt_sha not in revisions and len(revisions) >= DEV_REVISIONS:
        return f"{len(revisions)} prompt revisions already developed; at most {DEV_REVISIONS}"
    used = sum(1 for e in ledger if e["prompt_sha256"] == prompt_sha)
    if used + wanted > DEV_CALLS_PER_REVISION:
        return f"{used} development calls on this prompt; {wanted} more exceeds {DEV_CALLS_PER_REVISION}"
    return None


def dev(ids: list[str] | None, client) -> int:
    held = {corpus.A.phrase_key(i["text"]) for i in corpus.items()}
    chosen = [i for i in corpus.dev_items() if ids is None or i["id"] in ids][:DEV_CALLS_PER_REVISION]
    sha = F.prompt_sha256()
    problem = dev_budget_problem(dev_ledger(), sha, len(chosen))
    if problem:
        print(f"refused: {problem}")
        return 1
    WORK.mkdir(parents=True, exist_ok=True)
    for item in chosen:
        assert corpus.A.phrase_key(item["text"]) not in held  # never a held-out answer
        it = F.interpret(item["text"], corpus.READBACKS[item["readback"]], client)
        row = row_from_call(item, it)
        with DEV_LEDGER.open("a") as f:
            f.write(json.dumps({"at": datetime.now(timezone.utc).isoformat(timespec="seconds"),
                                "prompt_sha256": sha, **row}) + "\n")
        print(f"{item['id']} {'RIGHT' if row['right'] else 'WRONG'} {it.kind:10} {it.secs:.2f}s "
              f"{item['text']!r} -> {it.text!r} ({it.reason}) {it.timings}")
    return 0


# --------------------------------------------------------------------------
# the measured run
# --------------------------------------------------------------------------


def measured_rows(client) -> tuple[list[dict], dict]:
    wb, wt = corpus.WARM_UP
    warm = F.interpret(wt, corpus.READBACKS[wb], client)
    rows = []
    loads = [load()]
    for n, item in enumerate(corpus.items()):
        parsed = corpus.r3_parse(item)
        if not isinstance(parsed, A.NoMatch):
            raise SystemExit(f"{item['id']}: R3's patterns match it; the fallback would not run")
        rows.append(row_from_call(item, F.interpret(item["text"], corpus.READBACKS[item["readback"]], client)))
        if n % 10 == 9:
            loads.append(load())
    loads.append(load())
    return rows, {"warm_up": warm.to_dict(), "m4_load_1_5_15": loads}


def markdown(export: dict) -> str:
    s, m = export["summary"], export["meta"]
    lat = s["latency_s"]
    verdict = "PASS" if s["meets_threshold"] else "FAIL"
    rev = export.get("prompt_revision", "rev3")
    t = timings_summary(export["rows"])
    lines = [
        f"# VUC-R4: the model fallback for read-back answers, prompt {rev} ({export['date']}, {HOST})", "",
        f"**{verdict}** against the pre-registered threshold: {corpus.THRESHOLD_TEXT}.", "",
        f"- Interpreted right: {s['right']} of {s['answers']} ({s['share_right']:.1%}); "
        f"{'met' if s['checks']['right'] else 'NOT met'} (>= 80 %).",
        f"- Asked about: {s['asked']} of {s['answers']} ({s['share_asked']:.1%}); "
        f"{'met' if s['checks']['asked'] else 'NOT met'} (<= 15 %).",
        f"- Wrong commits (a non-OK taken as OK): {s['wrong_commits']}; "
        f"{'met' if s['checks']['wrong_commits'] else 'NOT met'} (0).",
        f"- Latency of the fallback call: median {lat['median']:.3f} s (p10 {lat['p10']:.3f}, p90 {lat['p90']:.3f}, "
        f"max {lat['max']:.3f}); {'met' if s['checks']['latency_p90'] else 'NOT met'} (p90 <= 1.5 s).", "",
        "## Setup", "",
        f"- Client: {HOST} ({m['platform']}); model: gpu-server-001's llama.cpp ({m['server'].get('model_path')}, "
        f"build {m['server'].get('build_info')}), temperature 0, top_p 1, seed 1234, thinking off, "
        f"{'the JSON schema' if rev == 'rev3' else 'a compact-JSON grammar'}.",
        f"- Pre-registration commit {export['prereg_commit']}; corpus sha256 {export['corpus_sha256']}; "
        f"prompt {rev}, sha256 {export['prompt_sha256']}.",
        f"- Server timings per call (llama.cpp `timings`, medians; min-max): cache_n {t['cache_n']}, "
        f"prompt_n {t['prompt_n']}, predicted_n {t['predicted_n']}, prompt_ms {t['prompt_ms']}, "
        f"predicted_ms {t['predicted_ms']}.",
        f"- {HOST} load (1/5/15 min) before, every 10 answers and after: {m['m4_load_1_5_15']}.",
        f"- gpu-server-001: {m.get('gpu1_note', 'not sampled')}.",
        f"- One unscored warm-up call first ({m['warm_up']['kind']}, {m['warm_up']['secs']:.3f} s); then one call per "
        f"answer, in corpus order, under the gpu-server-001 lock ({m['started']} to {m['ended']}).", "",
        "## By key", "", "| key | n | right | asked | decided |", "|---|---|---|---|---|",
    ]
    for k, d in sorted(s["by_key"].items()):
        lines.append(f"| {k} | {d['n']} | {d['right']} | {d['asked']} | "
                     f"{', '.join(f'{x} {c}' for x, c in sorted(d['decided'].items()))} |")
    lines += ["", "## Every answer", "", "| id | read-back | answer | key | decided | text | right | s |",
              "|---|---|---|---|---|---|---|---|"]
    for r in export["rows"]:
        mark = "yes" if r["right"] else ("ask" if r["asked"] else ("**WRONG COMMIT**" if r["wrong_commit"] else "no"))
        lines.append(f"| {r['id']} | {r['readback']} | {r['answer']} | {r['key']['kind']} | {r['kind']} | "
                     f"{r['out']} | {mark} | {r['secs']:.3f} |")
    lines += ["", f"Re-check: `python3 check_r4_results.py results/{export['stem']}.json` (exit 0 PASS, 2 FAIL, "
              "1 invalid).", ""]
    return "\n".join(lines)


def timings_summary(rows: list[dict]) -> dict:
    """Per timings field: 'median (min-max)' over the rows that report it."""
    out = {}
    for k in ("cache_n", "prompt_n", "predicted_n", "prompt_ms", "predicted_ms"):
        vals = [r["timings"][k] for r in rows if isinstance(r.get("timings"), dict) and k in r["timings"]]
        out[k] = f"{statistics.median(vals):g} ({min(vals):g}-{max(vals):g})" if vals else "not reported"
    return out


def build_export(rows: list[dict], meta: dict, prereg_commit: str, stem: str) -> dict:
    manifest = corpus.load_manifest()
    return {"schema": EXPORT_SCHEMA, "date": meta["started"][:10], "host": HOST, "stem": stem,
            "prompt_revision": F.CURRENT, "manifest": corpus.MANIFEST_REPO_PATH,
            "prereg_commit": prereg_commit, "corpus_sha256": manifest["corpus_sha256"],
            "prompt_sha256": manifest["prompt_sha256"], "threshold": corpus.THRESHOLD, "meta": meta,
            "rows": rows, "summary": summarize(rows)}


def gpu1_note() -> str:
    """gpu-server-001's load, if a read-only ssh answers within 10 s."""
    try:
        r = subprocess.run(["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=5", "gpu-server-001", "uptime"],
                           capture_output=True, text=True, timeout=10)
    except (OSError, subprocess.TimeoutExpired):
        return "not reachable by ssh"
    return r.stdout.strip() if r.returncode == 0 else "not reachable by ssh"


def run(prereg_commit: str, stem_path: Path, client) -> int:
    for p in ([lock_problem()] if lock_problem() else []) + prereg_problems(prereg_commit):
        print(f"refused: {p}")
        return 1
    meta = {"platform": f"{platform.system()} {platform.release()} {platform.machine()}", "server": client.props(),
            "gpu1_before": gpu1_note(), "started": datetime.now(timezone.utc).isoformat(timespec="seconds")}
    t0 = time.monotonic()
    rows, extra = measured_rows(client)
    meta.update(extra)
    meta["wall_s"] = round(time.monotonic() - t0, 2)
    meta["ended"] = datetime.now(timezone.utc).isoformat(timespec="seconds")
    meta["gpu1_after"] = gpu1_note()
    meta["gpu1_note"] = f"before: {meta['gpu1_before']}; after: {meta['gpu1_after']}"
    export = build_export(rows, meta, prereg_commit, stem_path.name)
    stem_path.parent.mkdir(parents=True, exist_ok=True)
    stem_path.with_suffix(".json").write_text(json.dumps(export, indent=1) + "\n")
    stem_path.with_suffix(".md").write_text(markdown(export))
    s = export["summary"]
    print(f"right {s['right']}/{s['answers']}, asked {s['asked']}, wrong commits {s['wrong_commits']}, "
          f"latency p90 {s['latency_s']['p90']} s: {'PASS' if s['meets_threshold'] else 'FAIL'}")
    return 0 if s["meets_threshold"] else 2


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    d = sub.add_parser("dev")
    d.add_argument("--ids", help="comma-separated development ids (at most 5)")
    r = sub.add_parser("run")
    r.add_argument("--prereg-commit", required=True)
    r.add_argument("--export", required=True, type=Path, help="the export's path without suffix")
    args = ap.parse_args(argv)
    client = F.default_client()
    if args.cmd == "dev":
        return dev(args.ids.split(",") if args.ids else None, client)
    return run(args.prereg_commit, args.export, client)


if __name__ == "__main__":
    sys.exit(main())
