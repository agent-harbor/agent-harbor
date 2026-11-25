#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check a brief-coverage export (coverage.py; VUC-C1's vuc_c1_brief_coverage).

    python3 check_coverage.py results/2026-11-22-gpu-server-001-brief-coverage.json

Exit 0 when every check holds, 1 with the problems listed otherwise. The
score is recomputed from the export and the committed pre-registration
(preregistration/judging.md), never taken from the export's summary:
- the pre-registration files' sha256 (situations, judging rules, reader and
  grader prompts) equal the ones the run recorded, so the run used them;
- every one of the 60 pre-registered questions has exactly one primary
  record and one secondary (summary) record, and no other question appears;
- each exact check is recomputed from the answer and the pre-registered
  `must_contain` (normalise() and exact_check() below, judging.md
  "Scoring"); a question is answered when the grader said `correct` and the
  exact check passes or does not apply;
- each brief's Markdown has the template's sections for its situation's
  kind (template.check_markdown: Why now for urgent calls only), and the
  summary's token count is within the limit;
- the counts, the Wilson interval, the cluster bootstrap, the agreement and
  kappa, the token medians and the verdict equal the export's summary;
- the Markdown table next to the export equals markdown(export).
It prints the per-situation table and the verdict.

Standard library only (python3 with no venv), like the latency checkers.
The token counts themselves are taken from the export: recounting them needs
the talker's tokenizer (`./run.sh recount <export>` does it).
"""

from __future__ import annotations

import hashlib
import json
import math
import random
import re
import sys
import unicodedata
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import template as tpl  # noqa: E402

SCHEMA = "voice-poc.brief.coverage.v1"
PREREG = HERE / "preregistration"
PREREG_FILES = {
    "situations": PREREG / "situations.json",
    "judging": PREREG / "judging.md",
    "reader_prompt": HERE / "prompts" / "reader.txt",
    "grader_prompt": HERE / "prompts" / "grader.txt",
}
# Run 2 (preregistration/run2.md): only the grader prompt changes, and the
# briefs, summaries, token counts and reader answers are reused verbatim from
# run 1's export, whose sha256 run2.md fixes.
RUN2_FILES = dict(PREREG_FILES, grader_prompt=HERE / "prompts" / "grader_run2.txt", run2=PREREG / "run2.md")
# Run 3 (VUC-C9, preregistration/run3.md): the briefs are written again with
# Expected questions and read again, then graded with run 2's grader. It is
# bound to run 2's rules too, and to the writer prompts that wrote it.
RUN3_FILES = dict(RUN2_FILES, run3=PREREG / "run3.md",
                  writer_brief=HERE / "prompts" / "writer_brief.txt",
                  writer_summary=HERE / "prompts" / "writer_summary.txt",
                  writer_summary_shorter=HERE / "prompts" / "writer_summary_shorter.txt")
RUN1_EXPORT = HERE / "results" / "2026-11-22-gpu-server-001-brief-coverage.json"
RUN1_EXPORT_SHA256 = "7c24240a6efd0c74baf48fef62147aa5057d86d99b29adfd0045cc5ba35541d8"
# The pre-registered threshold (approved 2026-11-22 by Zahary Karadjov).
THRESHOLD = {"questions": 60, "answered_min": 48, "share_min": 0.80, "situations": 12,
             "summary_token_limit": 4000, "summaries_within_min": 12}
BOOTSTRAP_RESAMPLES = 10_000
BOOTSTRAP_SEED = 0
VERDICTS = ("correct", "incorrect", "not_answered")


# --------------------------------------------------------------------------
# scoring (judging.md, "Scoring")
# --------------------------------------------------------------------------

def normalise(text: str) -> str:
    """judging.md's normalisation: NFKC and lower case, dashes unified,
    thousands separators between digits removed, everything but a-z and 0-9
    a space, spaces collapsed."""
    text = unicodedata.normalize("NFKC", text).lower()
    text = re.sub("[‐-―−]", "-", text)
    text = re.sub(r"(?<=\d)[,  ](?=\d{3}(?!\d))", "", text)
    return re.sub(r"[^a-z0-9]+", " ", text).strip()


def exact_check(answer: str, must_contain: list[list[str]]) -> dict:
    """Every group must be matched by one of its alternatives, as whole
    words of the normalised answer. `applies` is false for an empty list."""
    hay = f" {normalise(answer)} "
    missing = [group for group in must_contain if not any(f" {normalise(a)} " in hay for a in group)]
    return {"applies": bool(must_contain), "passed": not missing, "missing": missing}


def answered(verdict: str, exact: dict) -> bool:
    """The primary score: the grader said correct, and the exact check
    passed or does not apply."""
    return verdict == "correct" and (exact["passed"] or not exact["applies"])


def wilson(k: int, n: int, z: float = 1.959963984540054) -> tuple[float, float]:
    """The Wilson score interval of k successes in n trials (95 % by default)."""
    if n == 0:
        return (0.0, 1.0)
    p = k / n
    centre = (p + z * z / (2 * n)) / (1 + z * z / n)
    half = z * math.sqrt(p * (1 - p) / n + z * z / (4 * n * n)) / (1 + z * z / n)
    return (max(0.0, centre - half), min(1.0, centre + half))


def cluster_bootstrap(per_situation: list[tuple[int, int]], resamples: int = BOOTSTRAP_RESAMPLES,
                      seed: int = BOOTSTRAP_SEED) -> tuple[float, float]:
    """Percentile 2.5-97.5 of the share answered, resampling situations
    (answered, asked) with replacement."""
    rng = random.Random(seed)
    m = len(per_situation)
    shares = []
    for _ in range(resamples):
        draw = [per_situation[rng.randrange(m)] for _ in range(m)]
        shares.append(sum(a for a, _ in draw) / sum(n for _, n in draw))
    shares.sort()
    return (shares[int(0.025 * resamples)], shares[min(resamples - 1, int(0.975 * resamples))])


def agreement(pairs: list[tuple[bool, bool]]) -> dict:
    """Percent agreement and Cohen's kappa of two binary scorings."""
    n = len(pairs)
    if n == 0:
        return {"n": 0, "agree": 0, "share": None, "kappa": None}
    agree = sum(a == b for a, b in pairs)
    pa = sum(a for a, _ in pairs) / n
    pb = sum(b for _, b in pairs) / n
    expected = pa * pb + (1 - pa) * (1 - pb)
    observed = agree / n
    kappa = None if expected == 1 else (observed - expected) / (1 - expected)
    return {"n": n, "agree": agree, "share": observed, "kappa": kappa}


def nearest_rank(values: list[float], q: float) -> float:
    """The q-quantile by nearest rank (judging.md: medians with p10 and p90)."""
    ordered = sorted(values)
    return ordered[max(0, math.ceil(q * len(ordered)) - 1)]


def spread(values: list[float]) -> dict:
    return {"median": nearest_rank(values, 0.5), "p10": nearest_rank(values, 0.1),
            "p90": nearest_rank(values, 0.9), "min": min(values), "max": max(values)}


# --------------------------------------------------------------------------
# summary and verdict
# --------------------------------------------------------------------------

def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def run_files(run: int) -> dict:
    """The pre-registration files a run is bound to (run 1: judging.md and
    grader.txt; run 2: also run2.md, with grader_run2.txt as the grader;
    run 3: also run3.md and the writer prompts)."""
    return {2: RUN2_FILES, 3: RUN3_FILES}.get(run, PREREG_FILES)


def prereg_hashes(run: int = 1) -> dict:
    return {name: sha256(path) for name, path in run_files(run).items()}


def run_of(export: dict) -> int:
    """Run 1's export predates the field; it is run 1."""
    return int(export.get("meta", {}).get("run", 1))


def check_reuse(export: dict, run1: dict) -> list[str]:
    """Run 2 must carry run 1's briefs, summaries, token counts and reader
    answers unchanged; only the gradings (and what follows from them) differ."""
    problems = []
    first = {s["id"]: s for s in run1["situations"]}
    for s in export["situations"]:
        old = first.get(s["id"])
        if old is None:
            problems.append(f"{s['id']}: not in run 1's export")
            continue
        for key in ("kind", "brief_markdown", "summary", "summary_tokens", "brief_tokens", "within_limit"):
            if s.get(key) != old.get(key):
                problems.append(f"{s['id']}: {key} differs from run 1's")
        for part in ("primary", "secondary"):
            olds = {r["question_id"]: r for r in old[part]}
            for r in s[part]:
                o = olds.get(r["question_id"])
                if o is None or r["answer"] != o["answer"]:
                    problems.append(f"{r['question_id']} ({part}): the answer differs from run 1's")
    return problems


def load_situations() -> list[dict]:
    return json.loads(PREREG_FILES["situations"].read_text())["situations"]


def score_records(records: list[dict], questions: dict) -> list[dict]:
    """Each record with its exact check and primary score recomputed."""
    out = []
    for r in records:
        exact = exact_check(r["answer"], questions[r["question_id"]]["must_contain"])
        out.append(dict(r, exact=exact, answered=answered(r["grader"]["verdict"], exact)))
    return out


def summarize(export: dict, situations: list[dict]) -> dict:
    """The summary of an export, recomputed from its raw records."""
    questions = {q["id"]: q for s in situations for q in s["questions"]}
    per = []
    primary_all, secondary_all = [], []
    for s in export["situations"]:
        prim = score_records(s["primary"], questions)
        sec = score_records(s["secondary"], questions)
        primary_all += prim
        secondary_all += sec
        per.append({"id": s["id"], "kind": s["kind"], "asked": len(prim),
                    "answered": sum(r["answered"] for r in prim),
                    "grader_correct": sum(r["grader"]["verdict"] == "correct" for r in prim),
                    "summary_answered": sum(r["answered"] for r in sec),
                    "summary_tokens": s["summary_tokens"], "brief_tokens": s["brief_tokens"],
                    "within_limit": s["summary_tokens"] <= THRESHOLD["summary_token_limit"]})
    n = len(primary_all)
    k = sum(r["answered"] for r in primary_all)
    applies = [r for r in primary_all if r["exact"]["applies"]]
    within = sum(p["within_limit"] for p in per)
    lo, hi = wilson(k, n)
    blo, bhi = cluster_bootstrap([(p["answered"], p["asked"]) for p in per])
    sk = sum(r["answered"] for r in secondary_all)
    passed = (n == THRESHOLD["questions"] and k >= THRESHOLD["answered_min"]
              and len(per) == THRESHOLD["situations"] and within >= THRESHOLD["summaries_within_min"])
    return {
        "per_situation": per,
        "questions": n,
        "answered": k,
        "share": k / n if n else None,
        "wilson95": [lo, hi],
        "cluster_bootstrap95": [blo, bhi],
        "grader_correct": sum(r["grader"]["verdict"] == "correct" for r in primary_all),
        "exact_applies": len(applies),
        "exact_passed": sum(r["exact"]["passed"] for r in applies),
        "grader_unparsed": sum(bool(r["grader"].get("unparsed")) for r in primary_all),
        "agreement": agreement([(r["grader"]["verdict"] == "correct", r["exact"]["passed"]) for r in applies]),
        "summaries_within_limit": within,
        "summary_tokens": spread([p["summary_tokens"] for p in per]),
        "brief_tokens": spread([p["brief_tokens"] for p in per]),
        "secondary_summary_answered": sk,
        "secondary_summary_share": sk / len(secondary_all) if secondary_all else None,
        "threshold": THRESHOLD,
        "passed": passed,
    }


def pct(x: float | None) -> str:
    return "n/a" if x is None else f"{100 * x:.1f} %"


def markdown(export: dict) -> str:
    """The short results table written next to the export."""
    s = export["summary"]
    m = export["meta"]
    lines = [
        f"# vuc_c1_brief_coverage, {m['date']}" + (f", run {m['run']}" if m.get("run", 1) != 1 else ""),
        "",
    ]
    if m.get("run", 1) == 2:
        lines += [f"Run 2 (`preregistration/run2.md`): run 1's briefs, summaries and answers "
                  f"(`{m['reused_from']['export']}`), graded again with `prompts/grader_run2.txt`.", ""]
    if m.get("run", 1) == 3:
        lines += ["Run 3 (`preregistration/run3.md`, VUC-C9): briefs written again with Expected questions, "
                  "read again, and graded with `prompts/grader_run2.txt`.", ""]
    lines += [
        f"Host {m['host']}; model `{m['props_start'].get('model_path')}` "
        f"(llama.cpp {m['props_start'].get('build_info')}) at `{m['endpoint']}`, temperature 0, seed {m['seed']}. "
        f"Export: `{m['export_name']}`; check: `python3 check_coverage.py results/{m['export_name']}`.",
        "",
        "| situation | kind | answered (of 5) | grader correct | summary tokens | brief tokens | "
        "answered from summary |",
        "| --------- | ---- | --------------- | -------------- | -------------- | ------------ | "
        "--------------------- |",
    ]
    for p in s["per_situation"]:
        lines.append(f"| {p['id']} | {p['kind']} | {p['answered']} | {p['grader_correct']} | {p['summary_tokens']} | "
                     f"{p['brief_tokens']} | {p['summary_answered']} |")
    a = s["agreement"]
    st, bt = s["summary_tokens"], s["brief_tokens"]
    lines += [
        "",
        f"- **Answered from the brief alone: {s['answered']} of {s['questions']}** ({pct(s['share'])}; "
        f"Wilson 95 % CI {pct(s['wilson95'][0])} to {pct(s['wilson95'][1])}; cluster bootstrap over situations "
        f"{pct(s['cluster_bootstrap95'][0])} to {pct(s['cluster_bootstrap95'][1])}). Threshold: at least "
        f"{THRESHOLD['answered_min']} of {THRESHOLD['questions']}.",
        f"- **Talker summary within {THRESHOLD['summary_token_limit']} tokens: {s['summaries_within_limit']} of "
        f"{len(s['per_situation'])}** (median {st['median']}, p10 {st['p10']}, p90 {st['p90']}, max {st['max']}; "
        "MiniCPM-o 4.5 tokenizer, the talker's system item).",
        f"- Brief size: median {bt['median']} tokens (p10 {bt['p10']}, p90 {bt['p90']}, max {bt['max']}).",
        f"- Grader and exact check: grader correct {s['grader_correct']} of {s['questions']}; exact check passed "
        f"{s['exact_passed']} of the {s['exact_applies']} where it applies; agreement {a['agree']} of {a['n']} "
        f"({pct(a['share'])}), Cohen's kappa "
        f"{'n/a' if a['kappa'] is None else format(a['kappa'], '.2f')}; grader replies unparsed: "
        f"{s['grader_unparsed']}.",
        f"- Secondary (no threshold): answered from the talker summary alone: {s['secondary_summary_answered']} of "
        f"{s['questions']} ({pct(s['secondary_summary_share'])}).",
        f"- **Verdict: {'PASS' if s['passed'] else 'FAIL'}** against the pre-registered threshold.",
    ]
    return "\n".join(lines) + "\n"


def layout_insensitive(md: str) -> str:
    """Markdown with the layout prettier and markdownlint may change on
    commit removed: table cell padding, separator-row dash runs, trailing
    spaces and blank-line runs. The words and figures must still match."""
    lines = []
    for line in md.splitlines():
        line = re.sub(r" {2,}", " ", line.strip())
        if re.fullmatch(r"\|( ?:?-+:? ?\|)+", line):
            line = re.sub(r"-+", "-", line)
        lines.append(line)
    return re.sub(r"\n{2,}", "\n\n", "\n".join(lines)).strip()


def _close(a, b) -> bool:
    if isinstance(a, float) or isinstance(b, float):
        return a is not None and b is not None and abs(a - b) < 1e-9
    if isinstance(a, (list, tuple)) and isinstance(b, (list, tuple)):
        return len(a) == len(b) and all(_close(x, y) for x, y in zip(a, b))
    if isinstance(a, dict) and isinstance(b, dict):
        return a.keys() == b.keys() and all(_close(a[x], b[x]) for x in a)
    return a == b


def check(export: dict, md_text: str | None, situations: list[dict] | None = None,
          hashes: dict | None = None, run1: dict | None = None, run1_sha256: str | None = None) -> list[str]:
    """Every problem with an export; empty when it holds."""
    problems = []
    if export.get("schema") != SCHEMA:
        return [f"schema {export.get('schema')!r} is not {SCHEMA}"]
    situations = situations if situations is not None else load_situations()
    run = run_of(export)
    if run not in (1, 2, 3):
        return [f"run {run} is not a pre-registered run"]
    hashes = hashes if hashes is not None else prereg_hashes(run)
    if run == 2:
        reused = export["meta"].get("reused_from", {})
        if run1 is None:
            run1_sha256 = sha256(RUN1_EXPORT)
            run1 = json.loads(RUN1_EXPORT.read_text())
        if reused.get("sha256") != RUN1_EXPORT_SHA256:
            problems.append(f"run 2 reused an export with sha256 {reused.get('sha256')}, not run 1's "
                            f"{RUN1_EXPORT_SHA256}")
        if run1_sha256 != RUN1_EXPORT_SHA256:
            problems.append(f"run 1's export now has sha256 {run1_sha256}, not the pre-registered "
                            f"{RUN1_EXPORT_SHA256}: it must not be modified")
        problems += check_reuse(export, run1)
    recorded = export["meta"].get("prereg_sha256", {})
    for name, digest in hashes.items():
        if recorded.get(name) != digest:
            problems.append(f"pre-registration file {name}: the run recorded sha256 {recorded.get(name)}, "
                            f"the committed file is {digest}")
    by_id = {s["id"]: s for s in situations}
    got = [s["id"] for s in export["situations"]]
    if sorted(got) != sorted(by_id) or len(got) != len(set(got)):
        problems.append(f"situations {got} are not the pre-registered {sorted(by_id)}, once each")
        return problems
    for s in export["situations"]:
        pre = by_id[s["id"]]
        if s["kind"] != pre["kind"]:
            problems.append(f"{s['id']}: kind {s['kind']} is not the pre-registered {pre['kind']}")
        want = [q["id"] for q in pre["questions"]]
        for part in ("primary", "secondary"):
            ids = [r["question_id"] for r in s[part]]
            if ids != want:
                problems.append(f"{s['id']}: {part} questions {ids} are not {want}")
            for r in s[part]:
                if r["grader"].get("verdict") not in VERDICTS:
                    problems.append(f"{r['question_id']} ({part}): verdict {r['grader'].get('verdict')!r}")
                q = next((q for q in pre["questions"] if q["id"] == r["question_id"]), None)
                if q is not None:
                    exact = exact_check(r["answer"], q["must_contain"])
                    if r.get("exact") != exact:
                        problems.append(f"{r['question_id']} ({part}): recorded exact check {r.get('exact')} "
                                        f"differs from the recomputed {exact}")
                    if r.get("answered") != answered(r["grader"].get("verdict"), exact):
                        problems.append(f"{r['question_id']} ({part}): recorded answered={r.get('answered')} "
                                        "differs from the recomputation")
        # Run 3's writer fills Expected questions; earlier runs' briefs predate them.
        for problem in tpl.check_markdown(s["brief_markdown"], pre["kind"],
                                          expected_questions_required=True if run == 3 else False):
            problems.append(f"{s['id']}: brief: {problem}")
        if s.get("within_limit") != (s["summary_tokens"] <= THRESHOLD["summary_token_limit"]):
            problems.append(f"{s['id']}: within_limit {s.get('within_limit')} contradicts "
                            f"{s['summary_tokens']} tokens")
    if problems:
        return problems
    again = summarize(export, situations)
    if not _close(again, export.get("summary")):
        diff = [k for k in again if not _close(again[k], export.get("summary", {}).get(k))]
        problems.append(f"the summary differs from a recomputation in: {', '.join(diff) or 'its keys'}")
    if md_text is not None and layout_insensitive(md_text) != layout_insensitive(markdown(dict(export, summary=again))):
        problems.append("the Markdown table is not markdown(export): regenerate it, do not edit it")
    return problems


def main(argv=None) -> int:
    argv = sys.argv[1:] if argv is None else argv
    if len(argv) != 1:
        print(__doc__.split("\n\n")[1])
        return 2
    path = Path(argv[0])
    export = json.loads(path.read_text())
    md_path = path.with_suffix(".md")
    problems = check(export, md_path.read_text() if md_path.exists() else None)
    if not md_path.exists():
        problems.append(f"no Markdown table at {md_path}")
    if problems:
        print(f"{path}: {len(problems)} problem(s):")
        for p in problems:
            print(f"  - {p}")
        return 1
    s = summarize(export, load_situations())
    print(markdown(dict(export, summary=s)))
    print(f"{path} (run {run_of(export)}): all checks hold; verdict {'PASS' if s['passed'] else 'FAIL'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
