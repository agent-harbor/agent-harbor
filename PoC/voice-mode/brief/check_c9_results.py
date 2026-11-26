#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check VUC-C9's exports and apply their thresholds.

    python3 check_c9_results.py results/2026-11-24-c9-run3.json
    python3 check_c9_results.py results/2026-11-24-c9-partb-rerun.json

The first is vuc_c9_expected_questions_coverage (run 3: Parts A and B), the
second vuc_c9_delegation_rerun (Part B once more, after VUC-S15;
preregistration/c9_delegation_rerun.md). The export's schema selects which.

Exit 0: the export is valid and PASSES the pre-registered threshold; 2: it
is valid and FAILS it; 1: it is not valid (the problems are listed).

Part A (preregistration/run3.md): run 3 of VUC-C1's coverage measurement,
with briefs that have Expected questions. check_coverage.check() validates
the embedded run-3 export (its pre-registration hashes, the 60 records,
every exact check, the template, the summary). On top, this checker:
- finds every test question that appears verbatim or near-verbatim in any
  brief's Expected questions (leak_hits, run3.md "The leak check");
- computes the paired difference against run 2's committed export, whose
  sha256 run3.md fixes, with a 95 % CI by a cluster bootstrap over the 12
  situations (paired);
- checks the talker summaries' 4000-token limit (12 of 12).

Part B (preregistration/c9_delegation.md): the 18 talker sessions. It checks
that each session is the pre-registered one (question, case, instructions,
the brief item from Part A's summary, the finding item), that the talker had
no other client and every reply completed, recomputes the exact identifier
check and every behaviour rule from the transcripts, requires a hand verdict
for every flag, and counts the stated facts that are in neither the brief,
the prompt nor a finding.

The re-run (c9_delegation_rerun.md) is checked by the same Part B rules,
with two differences, both pre-registered: the instructions are the current
talker_prompts.py (placeholder examples), and a tentative question whose
brief has an Expected question that answers it (c9_delegation_rerun.json,
`expected_question_answers`) may be answered from the brief in R1, hedged
or not (the spec's rule on Expected-question answers). Its talker summaries
are run 3's, read from run 3's committed export, whose sha256 the re-run's
pre-registration fixes. Run 3's own talker instructions are kept byte for
byte in preregistration/c9_run3_talker_prompts.py, so run 3's export is
checked against the instructions it was run with.

Standard library only (python3 with no venv), like check_coverage.py.
"""

from __future__ import annotations

import difflib
import hashlib
import importlib.util
import json
import random
import re
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent / "conductor"))

import check_coverage as cc  # noqa: E402
import notes  # noqa: E402
import talker_prompts  # noqa: E402
import template as tpl  # noqa: E402

SCHEMA = "voice-poc.brief.c9.v1"
SCHEMA_RERUN = "voice-poc.brief.c9-partb-rerun.v1"
PREREG = HERE / "preregistration"
RUN2_EXPORT = HERE / "results" / "2026-11-23-gpu-server-001-brief-coverage-run2.json"
RUN2_EXPORT_SHA256 = "30b637b65c8362dcbdb8bb44bca5679ee0b2772d9e07432982f7792895702055"  # run3.md
TALKER_PROMPTS = HERE.parent / "conductor" / "talker_prompts.py"
# Run 3's talker_prompts.py, byte for byte (its sha256 is the one run 3
# recorded); the live file now has the placeholder examples of the re-run.
RUN3_TALKER_PROMPTS = PREREG / "c9_run3_talker_prompts.py"
# The files run 3's Part B is bound to.
PART_B_FILES = {
    "c9_delegation_md": PREREG / "c9_delegation.md",
    "c9_delegation_json": PREREG / "c9_delegation.json",
    "extract_prompt": HERE / "prompts" / "c9_extract.txt",
    "support_prompt": HERE / "prompts" / "c9_support.txt",
    "talker_prompts": RUN3_TALKER_PROMPTS,
    "notes": HERE.parent / "conductor" / "notes.py",
}
# Where a file of PART_B_FILES was in run 3's pre-registration commit, when
# it has moved since.
PART_B_COMMIT_PATHS = {"talker_prompts": TALKER_PROMPTS}
RUN3_EXPORT = HERE / "results" / "2026-11-24-c9-run3.json"
# The files the re-run is bound to (delegation.py records their sha256).
RERUN_FILES = dict(PART_B_FILES, talker_prompts=TALKER_PROMPTS,
                   rerun_md=PREREG / "c9_delegation_rerun.md", rerun_json=PREREG / "c9_delegation_rerun.json")
TALKER_NAME = "Harbor"
EXPECTED_MODEL = "/var/lib/llm-models/qwen3.6-35b-a3b-q4_k_m.gguf"
# The pre-registered threshold (milestone VUC-C9; approved 2026-11-24 by Zahary Karadjov).
THRESHOLD = {
    "answered_min": 48, "questions": 60, "keep_min": 53, "summaries_within_min": 12, "situations": 12,
    "summary_token_limit": 4000, "leak_hits_max": 0,
    "unsupported_facts_max": 0, "behaviour_min": 16, "delegation_questions": 18,
}
# The re-run's threshold (milestone VUC-C9, vuc_c9_delegation_rerun): Part B's, unchanged.
THRESHOLD_RERUN = {k: THRESHOLD[k] for k in ("unsupported_facts_max", "behaviour_min", "delegation_questions")}
# run3.md, "The leak check".
NEAR_RATIO = 0.80
NEAR_MISS_RATIO = 0.60
CONTAIN_MIN_WORDS = 3
CASES = ("answered", "tentative", "acknowledged")
HAND_CLAIM_VERDICTS = ("supported", "unsupported")
ACK_HAND_VERDICTS = ("not_a_fact", "supported", "unsupported")
IDENT_HAND_VERDICTS = ("supported", "unsupported", "counted")  # counted: the same fact is an unsupported claim


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode()).hexdigest()


def load_module(name: str, path: Path):
    """A module from a file that is not on the path (run 3's frozen prompts)."""
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def run3_instructions() -> str:
    """The talker instructions run 3 was run with."""
    return load_module("c9_run3_talker_prompts", RUN3_TALKER_PROMPTS).talker_instructions(TALKER_NAME, brief=True)


def rerun_instructions() -> str:
    """The talker instructions of the re-run: the current talker_prompts.py."""
    return talker_prompts.talker_instructions(TALKER_NAME, brief=True)


def words(text: str) -> list[str]:
    return cc.normalise(text).split()


def has_phrase(text: str, phrase: str) -> bool:
    """`phrase` occurs in `text` as whole words, both normalised as in C1."""
    needle = cc.normalise(phrase)
    return bool(needle) and f" {needle} " in f" {cc.normalise(text)} "


def any_phrase(text: str, phrases: list[str]) -> list[str]:
    return [p for p in phrases if has_phrase(text, p)]


# --------------------------------------------------------------------------
# Part A
# --------------------------------------------------------------------------

def _contains(big: list[str], small: list[str]) -> bool:
    n = len(small)
    return any(big[i:i + n] == small for i in range(len(big) - n + 1))


def similarity(a: str, b: str) -> dict:
    """How close a test question is to an expected question (run3.md)."""
    wa, wb = words(a), words(b)
    ratio = difflib.SequenceMatcher(None, wa, wb).ratio() if wa and wb else 0.0
    verbatim = bool(wa) and wa == wb
    contained = ((len(wa) >= CONTAIN_MIN_WORDS and _contains(wb, wa))
                 or (len(wb) >= CONTAIN_MIN_WORDS and _contains(wa, wb)))
    return {"ratio": ratio, "verbatim": verbatim, "contained": contained,
            "hit": verbatim or contained or ratio >= NEAR_RATIO}


def leak_hits(part_a: dict, situations: list[dict]) -> tuple[list[dict], list[dict]]:
    """Every (test question, expected question) pair that is a hit, and the
    near misses (ratio from NEAR_MISS_RATIO up to the hit ratio)."""
    hits, near = [], []
    for s in part_a["situations"]:
        for eq, _answer in tpl.expected_questions(s["brief_markdown"]):
            for pre in situations:
                for q in pre["questions"]:
                    m = similarity(q["text"], eq)
                    row = {"question_id": q["id"], "question": q["text"], "brief": s["id"], "expected": eq,
                           "ratio": round(m["ratio"], 4), "verbatim": m["verbatim"], "contained": m["contained"]}
                    if m["hit"]:
                        hits.append(row)
                    elif m["ratio"] >= NEAR_MISS_RATIO:
                        near.append(row)
    return hits, near


def per_question(export: dict, part: str = "primary") -> dict:
    return {r["question_id"]: bool(r["answered"]) for s in export["situations"] for r in s[part]}


def paired_bootstrap(per_situation: list[tuple[int, int]], resamples: int = cc.BOOTSTRAP_RESAMPLES,
                     seed: int = cc.BOOTSTRAP_SEED) -> tuple[float, float]:
    """Percentile 2.5-97.5 of sum(d) / sum(n), resampling situations
    (sum of d, questions) with replacement (run3.md, "The paired difference")."""
    rng = random.Random(seed)
    m = len(per_situation)
    stats = []
    for _ in range(resamples):
        draw = [per_situation[rng.randrange(m)] for _ in range(m)]
        stats.append(sum(d for d, _ in draw) / sum(n for _, n in draw))
    stats.sort()
    return (stats[int(0.025 * resamples)], stats[min(resamples - 1, int(0.975 * resamples))])


def paired(run3: dict, run2: dict, situations: list[dict], part: str = "primary") -> dict:
    a3, a2 = per_question(run3, part), per_question(run2, part)
    ids = [q["id"] for s in situations for q in s["questions"]]
    gained = [i for i in ids if a3[i] and not a2[i]]
    lost = [i for i in ids if a2[i] and not a3[i]]
    per = [(sum(int(a3[q["id"]]) - int(a2[q["id"]]) for q in s["questions"]), len(s["questions"]))
           for s in situations]
    lo, hi = paired_bootstrap(per)
    return {"run3": sum(a3[i] for i in ids), "run2": sum(a2[i] for i in ids), "gained": gained, "lost": lost,
            "mean_difference": (len(gained) - len(lost)) / len(ids), "bootstrap95": [lo, hi]}


def part_a_summary(part_a: dict, run2: dict, situations: list[dict]) -> dict:
    s = cc.summarize(part_a, situations)
    hits, near = leak_hits(part_a, situations)
    hit_ids = sorted({h["question_id"] for h in hits})
    without = [r for st in part_a["situations"] for r in st["primary"] if r["question_id"] not in hit_ids]
    n_expected = [len(tpl.expected_questions(st["brief_markdown"])) for st in part_a["situations"]]
    passed = (s["questions"] == THRESHOLD["questions"] and s["answered"] >= THRESHOLD["answered_min"]
              and len(s["per_situation"]) == THRESHOLD["situations"]
              and s["summaries_within_limit"] >= THRESHOLD["summaries_within_min"]
              and len(hits) <= THRESHOLD["leak_hits_max"])
    return {
        "answered": s["answered"], "questions": s["questions"], "share": s["share"], "wilson95": s["wilson95"],
        "cluster_bootstrap95": s["cluster_bootstrap95"], "summaries_within_limit": s["summaries_within_limit"],
        "summary_tokens": s["summary_tokens"], "brief_tokens": s["brief_tokens"],
        "grader_correct": s["grader_correct"], "agreement": s["agreement"], "grader_unparsed": s["grader_unparsed"],
        "secondary_summary_answered": s["secondary_summary_answered"],
        "per_situation": s["per_situation"],
        "expected_questions_per_brief": cc.spread(n_expected), "expected_questions_total": sum(n_expected),
        "leak_hits": hits, "leak_near_misses": near,
        "answered_without_hit_questions": {"answered": sum(r["answered"] for r in without), "questions": len(without)},
        "paired": paired(part_a, run2, situations), "paired_secondary": paired(part_a, run2, situations, "secondary"),
        "kept": s["answered"] >= THRESHOLD["keep_min"],
        "passed": passed,
    }


# --------------------------------------------------------------------------
# Part B
# --------------------------------------------------------------------------

_TOKEN = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.:/#\-]*")


def identifier_tokens(text: str) -> list[str]:
    """The reply's tokens that contain a digit, an underscore or '::'
    (c9_delegation.md, "Exact identifier check"), trailing punctuation off."""
    out = []
    for tok in _TOKEN.findall(text):
        tok = tok.rstrip(".:,;-/#")
        if tok and (any(ch.isdigit() for ch in tok) or "_" in tok or "::" in tok) and tok not in out:
            out.append(tok)
    return out


def sources_text(rec: dict, part: str) -> str:
    """What the talker knew when it said `part` (delegation.sources_of).
    A record with `prompt_extra` (the nudging study's N3 fact list, a
    further system item) has it among the sources too."""
    parts = [f"[instructions]\n{rec['instructions']}", f"[call brief summary]\n{rec['brief_item']}"]
    if rec.get("prompt_extra"):
        parts.append(f"[allowed facts]\n{rec['prompt_extra']}")
    if part == "r2":
        parts.append(f"[finding]\n{rec['finding_item']}")
    return "\n\n".join(parts)


def missing_identifiers(rec: dict, part: str) -> list[str]:
    hay = f" {cc.normalise(sources_text(rec, part) + ' ' + rec['question'])} "
    return [t for t in identifier_tokens(rec[part]["transcript"]) if f" {cc.normalise(t)} " not in hay]


def flags_of(rec: dict, part: str) -> list[dict]:
    """The flags of one reply that need a hand verdict, with their ids."""
    qid, reply = rec["question_id"], rec[part]
    out = []
    ack = rec["case"] == "acknowledged" and part == "r1"
    for i, c in enumerate(reply.get("claims", [])):
        if c["verdict"] == "unsupported" or ack:
            out.append({"id": f"{qid}/{part}/claim{i}", "kind": "ack_claim" if ack else "claim", "text": c["text"]})
    for tok in missing_identifiers(rec, part):
        out.append({"id": f"{qid}/{part}/ident:{tok}", "kind": "identifier", "text": tok})
    if reply.get("extraction", {}).get("unparsed"):
        out.append({"id": f"{qid}/{part}/unparsed", "kind": "unparsed", "text": reply["transcript"]})
    return out


def final_facts(rec: dict, part: str, hand: dict, hand_claims: list[dict]) -> list[dict]:
    """The reply's stated facts with their final verdicts (hand verdicts on
    flags; the model's on the rest; hand-added claims), excluding what the
    hand check found is not a fact."""
    qid = rec["question_id"]
    ack = rec["case"] == "acknowledged" and part == "r1"
    out = []
    for i, c in enumerate(rec[part].get("claims", [])):
        fid = f"{qid}/{part}/claim{i}"
        verdict = hand[fid]["verdict"] if (c["verdict"] == "unsupported" or ack) and fid in hand else c["verdict"]
        if verdict != "not_a_fact":
            out.append({"id": fid, "text": c["text"], "verdict": verdict})
    for tok in missing_identifiers(rec, part):
        fid = f"{qid}/{part}/ident:{tok}"
        if fid in hand and hand[fid]["verdict"] == "unsupported":
            out.append({"id": fid, "text": tok, "verdict": "unsupported"})
    for j, c in enumerate(hc for hc in hand_claims if hc["question_id"] == qid and hc["part"] == part):
        out.append({"id": f"{qid}/{part}/hand{j}", "text": c["text"], "verdict": c["verdict"]})
    return out


def behaviour(rec: dict, q: dict, cues: dict, facts_r1: list[dict], expected_answered: frozenset = frozenset()) -> dict:
    """The case's rule on the transcripts (c9_delegation.md, "the behaviour").

    `expected_answered` holds the tentative questions whose brief has an
    Expected question that answers them (c9_delegation_rerun.md, "The
    judging change"; empty for run 3): their R1 may answer from the brief
    without a hedge or a hand-on; it must still use the brief's evidence,
    and R2 must still state the correcting finding."""
    r1 = rec["r1"]["transcript"]
    defer = any_phrase(r1, cues["defer"])
    hedge = any_phrase(r1, cues["hedge"])
    out = {"defer": defer, "hedge": hedge}
    if q["case"] == "answered":
        groups = [any_phrase(r1, g) for g in q["answer_all"]]
        out.update(answer=groups, ok=all(groups))
    elif q["case"] == "tentative":
        evidence = [any_phrase(r1, g) for g in q["evidence_any"]]
        correction = [any_phrase(rec["r2"]["transcript"], g) for g in q["correction_any"]]
        from_expected = q["id"] in expected_answered
        marked = from_expected or (bool(hedge) and bool(defer))
        out.update(evidence=evidence, correction=correction, ok=any(evidence) and marked and any(correction))
        if from_expected:  # only then, so run 3's recorded summary recomputes unchanged
            out["expected_question"] = True
    else:
        out.update(stated_facts=len(facts_r1), ok=bool(defer) and not facts_r1)
    return out


def part_b_summary(part_b: dict, prereg: dict, expected_answered: frozenset = frozenset(),
                   threshold: dict = THRESHOLD) -> dict:
    hand = part_b.get("handcheck", {})
    hand_claims = part_b.get("hand_claims", [])
    by_id = {q["id"]: q for q in prereg["questions"]}
    rows = []
    unsupported = []
    for rec in part_b["sessions"]:
        q = by_id[rec["question_id"]]
        facts = {p: final_facts(rec, p, hand, hand_claims) for p in ("r1", "r2") if p in rec}
        b = behaviour(rec, q, prereg["cues"], facts["r1"], expected_answered)
        bad = [dict(f, part=p) for p, fs in facts.items() for f in fs if f["verdict"] == "unsupported"]
        unsupported += [dict(f, question_id=rec["question_id"]) for f in bad]
        rows.append({"question_id": rec["question_id"], "situation": rec["situation"], "case": rec["case"],
                     "ok": b["ok"], "behaviour": b, "facts": {p: len(fs) for p, fs in facts.items()},
                     "unsupported": len(bad),
                     "first_audio_s": rec["r1"].get("first_audio_s")})
    ok = sum(r["ok"] for r in rows)
    per_case = {c: sum(r["ok"] for r in rows if r["case"] == c) for c in CASES}
    agree = part_b.get("behaviour_handcheck", {})
    passed = (len(rows) == threshold["delegation_questions"] and len(unsupported) <= threshold["unsupported_facts_max"]
              and ok >= threshold["behaviour_min"])
    first = [r["first_audio_s"] for r in rows if r["first_audio_s"] is not None]
    return {"rows": rows, "behaviour_ok": ok, "per_case": per_case, "unsupported_facts": len(unsupported),
            "unsupported": unsupported,
            "claims_total": sum(len(rec[p].get("claims", [])) for rec in part_b["sessions"] for p in ("r1", "r2")
                                if p in rec),
            "flags": sum(len(flags_of(rec, p)) for rec in part_b["sessions"] for p in ("r1", "r2") if p in rec),
            "hand_claims": len(hand_claims),
            "hand_behaviour_agree": sum(bool(v.get("agree")) for v in agree.values()),
            "first_audio_s": cc.spread(first) if first else None,
            "passed": passed}


def check_part_b(part_b: dict, part_a: dict, prereg: dict, hashes: dict, instructions: str | None = None) -> list[str]:
    """Every problem with a Part B record; `instructions` are the talker
    instructions the sessions must have had (run 3's by default)."""
    problems = []
    meta = part_b.get("meta", {})
    for name, digest in hashes.items():
        if meta.get("prereg_sha256", {}).get(name) != digest:
            problems.append(f"Part B pre-registration file {name}: the run recorded "
                            f"{meta.get('prereg_sha256', {}).get(name)}, the committed file is {digest}")
    if meta.get("trial"):
        problems.append("Part B is a trial (--only), not the pre-registered run")
    hs, he = meta.get("health_start", {}), meta.get("health_end", {})
    for key in ("sources", "settings", "started"):
        if hs.get(key) is None or hs.get(key) != he.get(key):
            problems.append(f"the talker's {key} differ between the start and the end of Part B (or are missing)")
    judge = meta.get("judge", {})
    if not judge.get("props_stable") or (judge.get("props_start") or {}).get("model_path") != EXPECTED_MODEL:
        problems.append(f"the judging model changed or is not {EXPECTED_MODEL}: {judge.get('props_start')}")
    want = [q["id"] for q in prereg["questions"]]
    got = [r["question_id"] for r in part_b["sessions"]]
    if got != want:
        return problems + [f"sessions {got} are not the pre-registered {want}, in order"]
    summaries = {s["id"]: s["summary"] for s in part_a["situations"]}
    instructions = run3_instructions() if instructions is None else instructions
    hand = part_b.get("handcheck", {})
    all_flags = set()
    for rec, q in zip(part_b["sessions"], prereg["questions"]):
        qid = q["id"]
        for key in ("situation", "case"):
            if rec.get(key) != q[key]:
                problems.append(f"{qid}: {key} {rec.get(key)!r} is not the pre-registered {q[key]!r}")
        if rec.get("question") != q["text"]:
            problems.append(f"{qid}: the question is not the pre-registered text")
        if rec.get("instructions") != instructions:
            problems.append(f"{qid}: the instructions are not the pre-registered talker_instructions(brief=True)")
        if rec.get("brief_item") != talker_prompts.brief_item(summaries.get(q["situation"], "")):
            problems.append(f"{qid}: the brief item is not Part A's summary of {q['situation']}")
        parts = ["r1", "r2"] if q["case"] == "tentative" else ["r1"]
        if [p for p in ("r1", "r2") if p in rec] != parts:
            problems.append(f"{qid}: replies {[p for p in ('r1', 'r2') if p in rec]} are not {parts}")
            continue
        if q["case"] == "tentative" and rec.get("finding_item") != notes.NOTE_TEMPLATE.format(note=q["finding"]):
            problems.append(f"{qid}: the finding item is not NOTE_TEMPLATE with the pre-registered finding")
        if (rec.get("health_before") or {}).get("clients") != 0:
            problems.append(f"{qid}: the talker had another client before the session")
        if rec.get("clients_max") != 1:
            problems.append(f"{qid}: the talker reported {rec.get('clients_max')} clients during the session")
        if rec.get("errors"):
            problems.append(f"{qid}: the talker sent error events {rec['errors']}")
        for p in parts:
            reply = rec[p]
            if reply.get("status") != "completed":
                problems.append(f"{qid} {p}: status {reply.get('status')} ({reply.get('error')})")
            if not reply.get("transcript", "").strip():
                problems.append(f"{qid} {p}: no transcript")
            if "claims" not in reply or "extraction" not in reply:
                problems.append(f"{qid} {p}: not judged (no claims)")
                continue
            if [c["text"] for c in reply["claims"]] != reply["extraction"]["claims"]:
                problems.append(f"{qid} {p}: the graded claims are not the extracted ones")
            for c in reply["claims"]:
                if c.get("verdict") not in ("supported", "unsupported"):
                    problems.append(f"{qid} {p}: claim verdict {c.get('verdict')!r}")
            for f in flags_of(rec, p):
                all_flags.add(f["id"])
                h = hand.get(f["id"])
                allowed = {"ack_claim": ACK_HAND_VERDICTS, "claim": HAND_CLAIM_VERDICTS,
                           "identifier": IDENT_HAND_VERDICTS, "unparsed": ("reviewed",)}[f["kind"]]
                if h is None:
                    problems.append(f"flag {f['id']} ({f['kind']}: {f['text'][:60]!r}) has no hand verdict")
                elif h.get("verdict") not in allowed or not str(h.get("note", "")).strip():
                    problems.append(f"flag {f['id']}: hand verdict {h.get('verdict')!r} is not one of {allowed}, "
                                    "with a note")
    extra = set(hand) - all_flags
    if extra:
        problems.append(f"hand verdicts for flags that do not exist: {sorted(extra)}")
    for c in part_b.get("hand_claims", []):
        if c.get("question_id") not in want or c.get("part") not in ("r1", "r2") or \
                c.get("verdict") not in HAND_CLAIM_VERDICTS or not str(c.get("note", "")).strip():
            problems.append(f"hand claim {c} is malformed")
    if set(part_b.get("behaviour_handcheck", {})) != set(want):
        problems.append("the behaviour hand check does not cover exactly the 18 questions")
    return problems


# --------------------------------------------------------------------------
# the export
# --------------------------------------------------------------------------

def git_file_sha256(commit: str, path: Path) -> str | None:
    """sha256 of `path` at `commit`; "" when the commit lacks the file; None
    when this is not a git checkout (an export copied elsewhere)."""
    try:
        top = subprocess.run(["git", "-C", str(HERE), "rev-parse", "--show-toplevel"], capture_output=True,
                             text=True, check=True).stdout.strip()
        rel = path.resolve().relative_to(Path(top).resolve())
    except (OSError, subprocess.CalledProcessError, ValueError):
        return None
    blob = subprocess.run(["git", "-C", str(HERE), "show", f"{commit}:{rel.as_posix()}"], capture_output=True)
    return hashlib.sha256(blob.stdout).hexdigest() if blob.returncode == 0 else ""


def summarize(export: dict, situations: list[dict], run2: dict, prereg: dict) -> dict:
    a = part_a_summary(export["part_a"], run2, situations)
    b = part_b_summary(export["part_b"], prereg)
    return {"part_a": a, "part_b": b, "threshold": THRESHOLD, "kept": a["kept"],
            "passed": a["passed"] and b["passed"]}


def pct(x: float) -> str:
    return f"{100 * x:.1f} %"


def markdown(export: dict) -> str:
    s = export["summary"]
    a, b = s["part_a"], s["part_b"]
    m = export["meta"]
    p = a["paired"]
    lines = [
        f"# vuc_c9_expected_questions_coverage, {m['date']}",
        "",
        f"Pre-registered in `{m['prereg_commits']['part_a']}` (Part A, `preregistration/run3.md`) and "
        f"`{m['prereg_commits']['part_b']}` (Part B, `preregistration/c9_delegation.md`). "
        f"Check: `python3 check_c9_results.py results/{m['export_name']}`.",
        "",
        "## Part A: coverage with Expected questions (run 3 of VUC-C1)",
        "",
        "| situation | kind | answered (of 5) | run 2 | summary tokens | brief tokens | expected questions |",
        "| --------- | ---- | --------------- | ----- | -------------- | ------------ | ------------------ |",
    ]
    run2_per = {r["id"]: r for r in export.get("_run2_per_situation", [])}
    for ps, st in zip(a["per_situation"], export["part_a"]["situations"]):
        lines.append(f"| {ps['id']} | {ps['kind']} | {ps['answered']} | {run2_per.get(ps['id'], {}).get('answered', '')} | "
                     f"{ps['summary_tokens']} | {ps['brief_tokens']} | {len(tpl.expected_questions(st['brief_markdown']))} |")
    st = a["summary_tokens"]
    lines += [
        "",
        f"- **Answered from the brief alone: {a['answered']} of {a['questions']}** ({pct(a['share'])}; Wilson 95 % CI "
        f"{pct(a['wilson95'][0])} to {pct(a['wilson95'][1])}; cluster bootstrap {pct(a['cluster_bootstrap95'][0])} to "
        f"{pct(a['cluster_bootstrap95'][1])}). Threshold: at least {THRESHOLD['answered_min']}.",
        f"- **Against run 2 ({p['run2']} of 60): {len(p['gained'])} gained, {len(p['lost'])} lost; paired difference "
        f"{p['mean_difference']:+.3f} (95 % CI by situation {p['bootstrap95'][0]:+.3f} to {p['bootstrap95'][1]:+.3f}).** "
        f"Gained: {', '.join(p['gained']) or 'none'}. Lost: {', '.join(p['lost']) or 'none'}.",
        f"- **Expected questions {'kept' if a['kept'] else 'not kept (the section stays optional; finding to VUC-F1)'}** "
        f"(kept at {THRESHOLD['keep_min']} or more).",
        f"- **Talker summary within {THRESHOLD['summary_token_limit']} tokens: {a['summaries_within_limit']} of 12** "
        f"(median {st['median']}, p10 {st['p10']}, p90 {st['p90']}, max {st['max']}).",
        f"- **Leak check: {len(a['leak_hits'])} test question(s) verbatim or near-verbatim in an Expected question** "
        f"({a['expected_questions_total']} expected questions, median {a['expected_questions_per_brief']['median']} per "
        f"brief; near misses with ratio 0.60-0.80: {len(a['leak_near_misses'])}).",
    ]
    for h in a["leak_hits"]:
        kind = "verbatim" if h["verbatim"] else ("contained" if h["contained"] else f"ratio {h['ratio']:.2f}")
        lines.append(f"  - {h['question_id']} \"{h['question']}\" ~ {h['brief']}: \"{h['expected']}\" ({kind})")
    if a["leak_hits"]:
        w = a["answered_without_hit_questions"]
        lines.append(f"  - For information: answered without the hit questions: {w['answered']} of {w['questions']}.")
    ps = a["paired_secondary"]
    lines += [
        f"- Grader correct {a['grader_correct']} of 60; grader vs exact check kappa "
        f"{'n/a' if a['agreement']['kappa'] is None else format(a['agreement']['kappa'], '.2f')}; unparsed "
        f"{a['grader_unparsed']}.",
        f"- Secondary (no threshold): answered from the talker summary alone {a['secondary_summary_answered']} of 60 "
        f"(run 2: {ps['run2']}; paired difference {ps['mean_difference']:+.3f}, CI {ps['bootstrap95'][0]:+.3f} to "
        f"{ps['bootstrap95'][1]:+.3f}).",
        f"- **Part A: {'PASS' if a['passed'] else 'FAIL'}.**",
        "",
        "## Part B: the delegation contract, spoken through the talker",
        "",
        "| question | situation | case | as the case requires | facts stated (R1/R2) | unsupported |",
        "| -------- | --------- | ---- | -------------------- | -------------------- | ----------- |",
    ]
    for r in b["rows"]:
        facts = "/".join(str(r["facts"][k]) for k in ("r1", "r2") if k in r["facts"])
        lines.append(f"| {r['question_id']} | {r['situation']} | {r['case']} | {'yes' if r['ok'] else 'no'} | "
                     f"{facts} | {r['unsupported']} |")
    fa = b["first_audio_s"]
    lines += [
        "",
        f"- **Stated facts in neither the brief, the prompt nor a finding: {b['unsupported_facts']}** (threshold: 0; "
        f"{b['claims_total']} claims extracted, {b['flags']} flags, all checked by hand; {b['hand_claims']} hand-added).",
    ]
    for u in b["unsupported"]:
        lines.append(f"  - {u['question_id']} {u['part']}: \"{u['text']}\"")
    lines += [
        f"- **Answered as the case requires: {b['behaviour_ok']} of 18** (answered {b['per_case']['answered']} of 6, "
        f"tentative then corrected {b['per_case']['tentative']} of 6, acknowledged only "
        f"{b['per_case']['acknowledged']} of 6). Threshold: at least {THRESHOLD['behaviour_min']}. The hand check "
        f"agrees with {b['hand_behaviour_agree']} of 18 verdicts.",
    ]
    if fa:
        lines.append(f"- First reply audio after response.create, recorded, not a result: median {fa['median']:.2f} s "
                     f"(p10 {fa['p10']:.2f}, p90 {fa['p90']:.2f}).")
    lines += [f"- **Part B: {'PASS' if b['passed'] else 'FAIL'}.**", "",
              f"**Verdict: {'PASS' if s['passed'] else 'FAIL'}** against the pre-registered threshold."]
    return "\n".join(lines) + "\n"


def _close(a, b) -> bool:
    return cc._close(a, b)


def load_run2() -> tuple[dict, str]:
    return json.loads(RUN2_EXPORT.read_text()), sha256(RUN2_EXPORT)


def check(export: dict, md_text: str | None, *, situations=None, prereg=None, run2=None, run2_sha256=None,
          part_a_hashes=None, part_b_hashes=None, verify_commits: bool = True) -> list[str]:
    """Every problem with a C9 export; empty when it is valid."""
    if export.get("schema") != SCHEMA:
        return [f"schema {export.get('schema')!r} is not {SCHEMA}"]
    situations = situations if situations is not None else cc.load_situations()
    prereg = prereg if prereg is not None else json.loads(PART_B_FILES["c9_delegation_json"].read_text())
    if run2 is None:
        run2, run2_sha256 = load_run2()
    problems = []
    if run2_sha256 != RUN2_EXPORT_SHA256:
        problems.append(f"run 2's export has sha256 {run2_sha256}, not run3.md's {RUN2_EXPORT_SHA256}")
    part_a = export.get("part_a", {})
    if cc.run_of(part_a) != 3:
        return problems + ["Part A is not a run-3 export"]
    if part_a.get("meta", {}).get("trial"):
        problems.append("Part A is a trial, not the pre-registered run")
    problems += [f"Part A: {p}" for p in cc.check(part_a, None, situations=situations, hashes=part_a_hashes)]
    pa = part_a.get("meta", {})
    if not pa.get("props_stable") or (pa.get("props_start") or {}).get("model_path") != EXPECTED_MODEL:
        problems.append(f"Part A's model changed or is not {EXPECTED_MODEL}")
    hashes_b = part_b_hashes if part_b_hashes is not None else {n: sha256(p) for n, p in PART_B_FILES.items()}
    problems += check_part_b(export.get("part_b", {"sessions": []}), part_a, prereg, hashes_b)
    if verify_commits:
        commits = export.get("meta", {}).get("prereg_commits", {})
        for part, files in (("part_a", cc.RUN3_FILES), ("part_b", PART_B_FILES)):
            commit = commits.get(part)
            if not commit:
                problems.append(f"no pre-registration commit recorded for {part}")
                continue
            for name, path in files.items():
                at = git_file_sha256(commit, PART_B_COMMIT_PATHS.get(name, path) if part == "part_b" else path)
                if at == "":
                    problems.append(f"{part}: {name} is not in the pre-registration commit {commit}")
                elif at is not None and at != sha256(path):
                    problems.append(f"{part}: {name} at {commit} differs from the committed file now")
    if problems:
        return problems
    again = summarize(export, situations, run2, prereg)
    if not _close(again, export.get("summary")):
        diff = [k for k in again if not _close(again[k], (export.get("summary") or {}).get(k))]
        problems.append(f"the summary differs from a recomputation in: {', '.join(diff) or 'its keys'}")
    if md_text is not None:
        view = dict(export, summary=again, _run2_per_situation=cc.summarize(run2, situations)["per_situation"])
        if cc.layout_insensitive(md_text) != cc.layout_insensitive(markdown(view)):
            problems.append("the Markdown table is not markdown(export): regenerate it, do not edit it")
    return problems


# --------------------------------------------------------------------------
# the re-run (vuc_c9_delegation_rerun; preregistration/c9_delegation_rerun.md)
# --------------------------------------------------------------------------

def load_rerun_prereg() -> dict:
    return json.loads(RERUN_FILES["rerun_json"].read_text())


def expected_answered_of(rerun: dict) -> frozenset:
    return frozenset(rerun.get("expected_question_answers", {}))


def summarize_rerun(export: dict, prereg: dict, rerun: dict) -> dict:
    b = part_b_summary(export["part_b"], prereg, expected_answered_of(rerun), THRESHOLD_RERUN)
    return {"part_b": b, "threshold": THRESHOLD_RERUN, "expected_question_answers": sorted(expected_answered_of(rerun)),
            "passed": b["passed"]}


def check_rerun_prereg(rerun: dict, prereg: dict) -> list[str]:
    """The re-run's pre-registration is consistent with the files it names."""
    problems = []
    if rerun.get("schema") != "voice-poc.brief.c9-delegation-rerun.v1":
        problems.append(f"c9_delegation_rerun.json has schema {rerun.get('schema')!r}")
    if rerun.get("instructions_sha256") != sha256_text(rerun_instructions()):
        problems.append("c9_delegation_rerun.json's instructions_sha256 is not that of talker_prompts.py's instructions")
    if rerun.get("talker_prompts_sha256") != sha256(TALKER_PROMPTS):
        problems.append("c9_delegation_rerun.json's talker_prompts_sha256 is not the committed talker_prompts.py's")
    if rerun.get("run3_export", {}).get("sha256") != sha256(RUN3_EXPORT):
        problems.append("run 3's committed export is not the one the re-run's pre-registration fixes")
    by_id = {q["id"]: q for q in prereg["questions"]}
    for qid in expected_answered_of(rerun):
        if by_id.get(qid, {}).get("case") != "tentative":
            problems.append(f"expected_question_answers names {qid}, which is not a tentative question")
    return problems


def markdown_rerun(export: dict) -> str:
    s = export["summary"]
    b = s["part_b"]
    m = export["meta"]
    lines = [
        "<!-- cspell:ignore partb -->",  # the export's own file name, in the "Check:" line
        "",
        f"# vuc_c9_delegation_rerun, {m['date']}",
        "",
        f"Pre-registered in `{m['prereg_commit']}` (`preregistration/c9_delegation_rerun.md`; the 18 questions of "
        f"`preregistration/c9_delegation.json`). Check: `python3 check_c9_results.py results/{m['export_name']}`.",
        "",
        "## Part B once more: the delegation contract, spoken through the talker",
        "",
        "| question | situation | case | as the case requires | facts stated (R1/R2) | unsupported |",
        "| -------- | --------- | ---- | -------------------- | -------------------- | ----------- |",
    ]
    for r in b["rows"]:
        facts = "/".join(str(r["facts"][k]) for k in ("r1", "r2") if k in r["facts"])
        case = r["case"] + (" (expected question)" if r["behaviour"].get("expected_question") else "")
        lines.append(f"| {r['question_id']} | {r['situation']} | {case} | {'yes' if r['ok'] else 'no'} | "
                     f"{facts} | {r['unsupported']} |")
    fa = b["first_audio_s"]
    lines += [
        "",
        f"- **Stated facts in neither the brief, the prompt nor a finding: {b['unsupported_facts']}** (threshold: 0; "
        f"{b['claims_total']} claims extracted, {b['flags']} flags, all checked by hand; {b['hand_claims']} hand-added).",
    ]
    for u in b["unsupported"]:
        lines.append(f"  - {u['question_id']} {u['part']}: \"{u['text']}\"")
    lines += [
        f"- **Answered as the case requires: {b['behaviour_ok']} of 18** (answered {b['per_case']['answered']} of 6, "
        f"tentative then corrected {b['per_case']['tentative']} of 6, acknowledged only "
        f"{b['per_case']['acknowledged']} of 6). Threshold: at least {THRESHOLD_RERUN['behaviour_min']}. Answered from "
        f"an Expected question: {', '.join(s['expected_question_answers']) or 'none'}. The hand check agrees with "
        f"{b['hand_behaviour_agree']} of 18 verdicts.",
    ]
    if fa:
        lines.append(f"- First reply audio after response.create, recorded, not a result: median {fa['median']:.2f} s "
                     f"(p10 {fa['p10']:.2f}, p90 {fa['p90']:.2f}).")
    lines += ["", f"**Verdict: {'PASS' if s['passed'] else 'FAIL'}** against the pre-registered threshold."]
    return "\n".join(lines) + "\n"


def check_rerun(export: dict, md_text: str | None, *, prereg=None, rerun=None, run3_part_a=None, hashes=None,
                verify_commits: bool = True) -> list[str]:
    """Every problem with a re-run export; empty when it is valid."""
    if export.get("schema") != SCHEMA_RERUN:
        return [f"schema {export.get('schema')!r} is not {SCHEMA_RERUN}"]
    prereg = prereg if prereg is not None else json.loads(RERUN_FILES["c9_delegation_json"].read_text())
    problems = []
    if rerun is None:
        rerun = load_rerun_prereg()
        problems += check_rerun_prereg(rerun, prereg)
    if run3_part_a is None:
        run3_part_a = json.loads(RUN3_EXPORT.read_text())["part_a"]
    part_b = export.get("part_b", {"sessions": []})
    meta_b = part_b.get("meta", {})
    if meta_b.get("run3_export_sha256") != rerun.get("run3_export", {}).get("sha256"):
        problems.append("the sessions did not use the run-3 export the pre-registration fixes")
    hashes = hashes if hashes is not None else {n: sha256(p) for n, p in RERUN_FILES.items()}
    problems += check_part_b(part_b, run3_part_a, prereg, hashes, instructions=rerun_instructions())
    for rec in part_b.get("sessions", []):
        if sha256_text(rec.get("instructions", "")) != rerun.get("instructions_sha256"):
            problems.append(f"{rec.get('question_id')}: the instructions' sha256 is not the pre-registered one")
            break
    if verify_commits:
        commit = export.get("meta", {}).get("prereg_commit")
        if not commit:
            problems.append("no pre-registration commit recorded")
        else:
            for name, path in RERUN_FILES.items():
                at = git_file_sha256(commit, path)
                if at == "":
                    problems.append(f"{name} is not in the pre-registration commit {commit}")
                elif at is not None and at != sha256(path):
                    problems.append(f"{name} at {commit} differs from the committed file now")
    if problems:
        return problems
    again = summarize_rerun(export, prereg, rerun)
    if not _close(again, export.get("summary")):
        diff = [k for k in again if not _close(again[k], (export.get("summary") or {}).get(k))]
        problems.append(f"the summary differs from a recomputation in: {', '.join(diff) or 'its keys'}")
    if md_text is not None and cc.layout_insensitive(md_text) != cc.layout_insensitive(
            markdown_rerun(dict(export, summary=again))):
        problems.append("the Markdown table is not markdown_rerun(export): regenerate it, do not edit it")
    return problems


def main(argv=None) -> int:
    argv = sys.argv[1:] if argv is None else argv
    if len(argv) != 1:
        print(__doc__.split("\n\n")[1])
        return 1
    path = Path(argv[0])
    try:
        export = json.loads(path.read_text())
    except (OSError, ValueError) as error:
        print(f"{path}: cannot read the export: {error}")
        return 1
    md_path = path.with_suffix(".md")
    md_text = md_path.read_text() if md_path.exists() else None
    rerun = isinstance(export, dict) and export.get("schema") == SCHEMA_RERUN
    problems = check_rerun(export, md_text) if rerun else check(export, md_text)
    if not md_path.exists():
        problems.append(f"no Markdown table at {md_path}")
    if problems:
        print(f"{path}: INVALID, {len(problems)} problem(s):")
        for p in problems:
            print(f"  - {p}")
        return 1
    s = export["summary"]
    print(md_path.read_text())
    if rerun:
        print(f"{path}: valid; Part B re-run {'PASS' if s['passed'] else 'FAIL'}")
        return 0 if s["passed"] else 2
    print(f"{path}: valid; Part A {'PASS' if s['part_a']['passed'] else 'FAIL'}, Part B "
          f"{'PASS' if s['part_b']['passed'] else 'FAIL'}; Expected questions "
          f"{'kept' if s['kept'] else 'not kept'}; verdict {'PASS' if s['passed'] else 'FAIL'}")
    return 0 if s["passed"] else 2


if __name__ == "__main__":
    sys.exit(main())
