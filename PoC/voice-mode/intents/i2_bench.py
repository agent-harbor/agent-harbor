#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-I2's measurement: TaskDraft structuring (structuring.structure) of the
20 frozen dictations (i2_corpus.py): key-field accuracy, invented field
values and the structuring latency
(milestones/2026-11-21-Voice-Use-Cases.milestones.org, VUC-I2,
vuc_i2_taskdraft_field_accuracy).

    python3 i2_bench.py --export results/<date>-m4-i2    # one call per dictation (gpu1 lock)
    python3 check_i2_results.py results/<date>-m4-i2.json

The bench checks the fixture against its committed manifest and refuses to
run on one that is not committed. Each dictation gets one structuring call,
in fixture order, one at a time. The scoring is i2_corpus's pre-registered
rules (`score_row`, `summarize`), which the checker reuses.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import common as C  # noqa: E402
import i2_corpus as corpus  # noqa: E402
import structuring as S  # noqa: E402

SCHEMA = "voice-poc.vuc-i2.v1"
THRESHOLD = corpus.THRESHOLD


def prompt_sha256() -> str:
    return hashlib.sha256(json.dumps([S.SYSTEM, S.schema(corpus.CONTEXT), S.MAX_TOKENS],
                                     sort_keys=True).encode()).hexdigest()


def score_row(item: dict, raw: str | None, error: str | None = None) -> dict:
    """The scored fields of one row from the model's raw reply alone. raw
    None is an endpoint failure: every field wrong, nothing invented."""
    if raw is None:
        return {"fields": None, "field_right": {f: False for f in S.FIELDS}, "invented": [],
                "error": error or "no reply"}
    draft = S.parse_reply(raw)
    return {"fields": draft.fields, "field_right": S.score_draft(draft.fields, item["key"]),
            "invented": S.invented_values(draft.fields, item["text"], corpus.CONTEXT), "error": draft.error}


def summarize(rows: list[dict]) -> dict:
    total = sum(len(r["field_right"]) for r in rows)
    right = sum(sum(r["field_right"].values()) for r in rows)
    by_field = {f: sum(1 for r in rows if r["field_right"].get(f)) for f in S.FIELDS}
    by_kind: dict = {}
    for r in rows:
        k = by_kind.setdefault(r["kind"], {"fields": 0, "right": 0})
        k["fields"] += len(r["field_right"])
        k["right"] += sum(r["field_right"].values())
    invented = sum(len(r["invented"]) for r in rows)
    secs = [r["secs"] for r in rows if r.get("secs") is not None]
    lat = C.spread(secs)
    acc = round(right / total, 4) if total else None
    failed = sum(1 for r in rows if r.get("secs") is None)
    return {"dictations": len(rows), "key_fields": total, "right": right, "field_accuracy": acc,
            "by_field": by_field, "by_kind": by_kind, "invented": invented, "failed_calls": failed,
            "latency_s": lat,
            "meets_threshold": bool(acc is not None and acc >= THRESHOLD["field_accuracy_min"]
                                    and invented <= THRESHOLD["invented_max"] and lat["p90"] is not None
                                    and lat["p90"] <= THRESHOLD["latency_p90_max_s"] and failed == 0)}


def checked_manifest() -> tuple[dict, str]:
    problems = corpus.check()
    if problems:
        raise SystemExit("the fixture does not match its manifest: " + "; ".join(problems))
    sha = C.prereg_commit(corpus.MANIFEST)
    current = json.loads(corpus.MANIFEST.read_text())
    if C.manifest_at(sha, corpus.MANIFEST) != current:
        raise SystemExit(f"the manifest differs from its pre-registration commit {sha}: not running")
    return current, sha


def run() -> dict:
    manifest, sha = checked_manifest()
    client = C.TimedClient()
    meta = {"host": C.hostname(), "started": C.now(), "commit": C.head_commit(), "prereg_commit": sha,
            "backend": "the structuring prompt (structuring.py) on gpu-server-001's llama.cpp; no local-manager "
                       "DialogueBackend exists as runnable code",
            "llm": {"base": client.base, "model": S.llm.MODEL, "settings": S.llm.FIXED, "props": client.props()},
            "prompt_sha256": prompt_sha256(), "load_before": C.loads(C.LLM_HOST)}
    rows = []
    for item in corpus.items():
        row = {"id": item["id"], "kind": item["kind"], "text": item["text"], "key": item["key"]}
        try:
            draft = S.structure(item["text"], item["kind"], corpus.CONTEXT, client)
            row.update(raw=draft.raw, secs=draft.secs, finish_error=draft.error, timings=client.last_timings,
                       **score_row(item, draft.raw))
        except S.llm.LlmError as e:
            row.update(raw=None, secs=None, finish_error=None, timings={}, **score_row(item, None, str(e)[:300]))
        row["host_load1"] = round(os.getloadavg()[0], 2)
        rows.append(row)
        print(f"{row['id']} {row['secs']}s right {sum(row['field_right'].values())}/7 invented "
              f"{len(row['invented'])}", flush=True)
    meta.update(finished=C.now(), load_after=C.loads(C.LLM_HOST))
    return {"schema": SCHEMA, "threshold": THRESHOLD, "corpus_sha256": manifest["corpus_sha256"],
            "prereg_commit": sha, "meta": meta, "rows": rows, "summary": summarize(rows)}


def markdown(export: dict, stem: str) -> str:
    s, m = export["summary"], export["meta"]
    lb, la = m["load_before"], m["load_after"]
    lat = s["latency_s"]
    lines = ["<!-- cspell:disable -->", "", f"# VUC-I2 TaskDraft structuring ({stem})", "",
             f"20 dictations (projects, specs, long tasks), 140 key fields, corpus sha256 `{export['corpus_sha256']}`, "
             f"pre-registered in `{export['prereg_commit'][:12]}`. Backend: {m['backend']} (Qwen3.6-35B-A3B, "
             f"temperature 0, seed 1234); commit `{m['commit']['sha'][:12]}`"
             f"{' (dirty)' if m['commit']['dirty'] else ''}, prompt sha256 `{m['prompt_sha256'][:12]}`.", "",
             "## Result", "",
             f"Key fields right: {s['right']} / {s['key_fields']} ({s['field_accuracy']:.1%}); invented values: "
             f"{s['invented']}; failed calls: {s['failed_calls']}; structuring latency median {lat['median']} s, "
             f"p10 {lat['p10']}, p90 {lat['p90']} (n {lat['n']}). Threshold (approved 2026-11-25 by Zahary "
             f"Karadjov: >= 85 %, 0 invented, p90 <= 10 s): **{'PASS' if s['meets_threshold'] else 'FAIL'}**.", "",
             f"Load: {lb['host']['host']} {lb['host']['loadavg'][0]} -> {la['host']['loadavg'][0]}; gpu-server-001 "
             f"{(lb[C.LLM_HOST].get('loadavg') or ['?'])[0]} -> {(la[C.LLM_HOST].get('loadavg') or ['?'])[0]} "
             f"(a shared CI host; its load slows llama.cpp's generation).", "",
             "| field | right of 20 |", "|-|-|"]
    for f, v in s["by_field"].items():
        lines.append(f"| {f} | {v} |")
    lines += ["", "| kind | key fields | right |", "|-|-|-|"]
    for k, v in s["by_kind"].items():
        lines.append(f"| {k} | {v['fields']} | {v['right']} |")
    lines += ["", "## Wrong fields and invented values", ""]
    for r in export["rows"]:
        wrong = [f for f, ok in r["field_right"].items() if not ok]
        if wrong or r["invented"]:
            got = {f: (r["fields"] or {}).get(f) for f in wrong}
            want = {f: r["key"][f] for f in wrong}
            lines.append(f"- {r['id']} ({r['kind']}): wrong {wrong}; got {json.dumps(got)}; key {json.dumps(want)}; "
                         f"invented {json.dumps(r['invented'])}")
    lines.append("")
    return "\n".join(lines)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--export", required=True)
    args = ap.parse_args(argv)
    export = run()
    stem = Path(args.export)
    stem.parent.mkdir(parents=True, exist_ok=True)
    Path(f"{stem}.json").write_text(json.dumps(export, indent=1, ensure_ascii=False) + "\n")
    Path(f"{stem}.md").write_text(markdown(export, stem.name))
    s = export["summary"]
    print(f"fields right {s['right']}/{s['key_fields']} ({s['field_accuracy']:.1%}), invented {s['invented']}, "
          f"latency p90 {s['latency_s']['p90']} s: {'PASS' if s['meets_threshold'] else 'FAIL'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
