#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check VUC-C9's cell QC (Q-cascade) and apply its threshold.

    python3 check_c9_cascade.py results/<day>-c9-cascade.json

Exit 0: the export is valid and QC PASSES; 2: it is valid and QC FAILS; 1:
it is not valid (the problems listed).

The pre-registration is preregistration/c9_cascade.{json,md}: the nudging
study's 18 questions, briefs, judging and threshold (c9_nudging.md,
approved 2026-11-24 by Zahary Karadjov), with the call demo's cascade
talker and prompt (the cell approved 2026-11-26 by Zahary Karadjov). This
checker:

- verifies the bound files (the bench, the call demo's prompt module and
  cascade, the judging prompts, the modules that build the brief item)
  against their pre-registered sha256 and against the pre-registration
  commit the export records, the call prompt and note template by their
  text's sha256, and the run's recorded hashes against the pre-registered
  ones;
- checks the run is the pre-registered one: the chat settings (llm.py's,
  streamed; temperature 0, seed 1234), the STT model and the TTS voice,
  both locks held at the start and the end, the judge's and the talker's
  model unchanged;
- checks every session: the 18 questions in order, the call prompt
  (recomputed from call_mode.py, and by sha256), the talker item with the
  Expected questions (recomputed from run 3's committed export, and by
  sha256), the finding item (call_mode.CALL_NOTE_TEMPLATE), each user turn
  as CascadedTalker builds it from the recorded STT words, a non-empty STT
  transcript, each reply's sentences as the cascade's splitter cuts the
  model's text, every sentence spoken (TTS audio and a first chunk), the
  spoken text being those sentences, and its speech_s being the first
  sentence's first chunk;
- recomputes the judging of the nudging study (check_c9_nudging.run_summary:
  check_c9_results.py's Part B flags, hand verdicts, final facts and case
  rules, with the Expected-question rule for B08 and B14);
- applies the threshold: 0 stated facts in neither the brief, the prompt
  nor a finding, and at least 16 of 18 answered as the case requires.

Reported, not gated: speech_s and its parts (STT, first token, TTS first
chunk) with median, p10 and p90; how many STT transcripts match the
question's words. Standard library only.
"""

from __future__ import annotations

import datetime as dt
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent / "conductor"))

import cascade_cell as cell  # noqa: E402
import check_c9_nudging as chk  # noqa: E402
import check_c9_results as c9  # noqa: E402
import check_coverage as cc  # noqa: E402
import nudging  # noqa: E402

SCHEMA = "voice-poc.brief.c9-cascade.v1"
SCHEMA_SESSIONS = cell.SCHEMA_SESSIONS
PREREG_JSON = cell.PREREG_JSON
RUN = f"{cell.CELL}-1"
# The pre-registered threshold, unchanged from the nudging study (N-1).
THRESHOLD = {k: chk.THRESHOLD[k] for k in ("unsupported_facts_max", "behaviour_min", "delegation_questions")}
HAND_KEYS = ("handcheck", "hand_claims", "behaviour_handcheck")


def load_prereg() -> dict:
    return json.loads(PREREG_JSON.read_text())


# --------------------------------------------------------------------------
# the run
# --------------------------------------------------------------------------

def check_reply(name: str, qid: str, part: str, reply: dict, want_turn: str, parts: dict) -> list[str]:
    """One reply: its user turn, its sentences, their audio and its speech_s."""
    where = f"{name} {qid} {part}"
    out = []
    if reply.get("user_turn") != want_turn:
        out.append(f"{where}: the user turn is not the cascade's (brief item, STT words, finding)")
    if reply.get("status") != "completed":
        out.append(f"{where}: status {reply.get('status')} ({reply.get('error')})")
    sentences = cell.split_all(reply.get("content", ""), parts["sentence_end"])
    if reply.get("sentences") != sentences:
        out.append(f"{where}: the sentences are not the cascade's split of the model's text")
    text = " ".join(sentences)
    if reply.get("transcript") != text or reply.get("talker_text") != text:
        out.append(f"{where}: the spoken text is not the model's sentences")
    if not text.strip():
        out.append(f"{where}: no spoken text")
    tts = reply.get("tts", [])
    if [t.get("sentence") for t in tts] != sentences:
        out.append(f"{where}: not every sentence was spoken, in order")
    elif any(not isinstance(t.get("first_s"), (int, float)) or not t.get("audio_s") for t in tts):
        out.append(f"{where}: a sentence has no audio")
    elif reply.get("speech_s") != tts[0]["first_s"]:
        out.append(f"{where}: speech_s is not the first sentence's first chunk")
    return out


def check_run(run: dict, prereg: dict, questions: list[dict], sits: dict) -> list[str]:
    """Every problem with the cell's run."""
    meta = run.get("meta", {})
    parts = prereg["cascade"]
    out = []
    if run.get("schema") != SCHEMA_SESSIONS:
        out.append(f"{RUN}: schema {run.get('schema')!r}")
    if (meta.get("cell"), meta.get("run")) != (cell.CELL, 1) or meta.get("dev"):
        out.append(f"{RUN}: the run records cell {meta.get('cell')} run {meta.get('run')}")
    if meta.get("prereg_sha256") != prereg["sha256"]:
        out.append(f"{RUN}: the run's file hashes are not the pre-registered ones")
    if meta.get("run3_export_sha256") != prereg["run3_export"]["sha256"]:
        out.append(f"{RUN}: the run did not use the run-3 export the pre-registration fixes")
    for key in ("llm", "judge"):
        m = meta.get(key, {})
        if not m.get("props_stable") or (m.get("props_start") or {}).get("model_path") != c9.EXPECTED_MODEL:
            out.append(f"{RUN}: the {key} model changed or is not {c9.EXPECTED_MODEL}")
    if (meta.get("llm") or {}).get("request") != prereg["llm"]["request"]:
        out.append(f"{RUN}: the chat settings are not the pre-registered ones")
    if (meta.get("stt") or {}).get("model") != prereg["stt"]["model"]:
        out.append(f"{RUN}: the STT model is not the pre-registered one")
    if {k: (meta.get("tts") or {}).get(k) for k in ("model", "voice")} != \
            {k: prereg["tts"][k] for k in ("model", "voice")}:
        out.append(f"{RUN}: the TTS model or voice is not the pre-registered one")
    if meta.get("cascade") != parts:
        out.append(f"{RUN}: the cascade's parts are not the pre-registered ones")
    for when in ("locks_start", "locks_end"):
        locks = meta.get(when) or {}
        if not all(locks.get(k) for k in cell.LOCKS):
            out.append(f"{RUN}: {when}: the gpu2 and gpu1 locks were not both held ({locks})")
    want = [q["id"] for q in questions]
    sessions = run.get("sessions", [])
    if [r.get("question_id") for r in sessions] != want:
        return out + [f"{RUN}: the sessions are not the 18 pre-registered questions in order"]
    instructions = cell.call_instructions()
    if c9.sha256_text(instructions) != prereg["prompt"]["instructions_sha256"]:
        out.append(f"{RUN}: the call prompt's sha256 is not the pre-registered one")
    hand = run.get("handcheck", {})
    all_flags = set()
    for rec, q in zip(sessions, questions):
        qid = q["id"]
        sit = sits[q["situation"]]
        for key, value in (("situation", q["situation"]), ("case", q["case"]), ("question", q["text"])):
            if rec.get(key) != value:
                out.append(f"{RUN} {qid}: {key} is not the pre-registered one")
        if rec.get("instructions") != instructions:
            out.append(f"{RUN} {qid}: the instructions are not the call prompt")
        item = nudging.item_for(sit)
        if rec.get("brief_item") != item or c9.sha256_text(item) != prereg["items_sha256"][q["situation"]]:
            out.append(f"{RUN} {qid}: the brief item is not run 3's summary with the Expected questions")
        stt = rec.get("stt") or {}
        if not str(stt.get("text", "")).strip():
            out.append(f"{RUN} {qid}: no STT transcript")
        parts_ = ["r1", "r2"] if q["case"] == "tentative" else ["r1"]
        if chk.reply_parts(rec) != parts_:
            out.append(f"{RUN} {qid}: replies {chk.reply_parts(rec)} are not {parts_}")
            continue
        finding = cell.finding_item(q["finding"]) if q["case"] == "tentative" else None
        if rec.get("finding_item") != finding:
            out.append(f"{RUN} {qid}: the finding item is not CALL_NOTE_TEMPLATE with the pre-registered finding")
        turns = cell.user_turns(str(stt.get("text", "")), item, finding, parts["system_note"])
        for p, turn in zip(parts_, turns):
            reply = rec[p]
            out += check_reply(RUN, qid, p, reply, turn, parts)
            if "claims" not in reply or "extraction" not in reply:
                out.append(f"{RUN} {qid} {p}: not judged")
                continue
            if [c["text"] for c in reply["claims"]] != reply["extraction"]["claims"]:
                out.append(f"{RUN} {qid} {p}: the graded claims are not the extracted ones")
            for f in c9.flags_of(rec, p):
                all_flags.add(f["id"])
                h = hand.get(f["id"])
                allowed = {"ack_claim": c9.ACK_HAND_VERDICTS, "claim": c9.HAND_CLAIM_VERDICTS,
                           "identifier": c9.IDENT_HAND_VERDICTS, "unparsed": ("reviewed",)}[f["kind"]]
                if h is None or h.get("verdict") not in allowed or not str(h.get("note", "")).strip():
                    out.append(f"{RUN}: flag {f['id']} ({f['kind']}: {f['text'][:50]!r}) needs a hand verdict "
                               f"in {allowed}, with a note")
    if set(hand) - all_flags:
        out.append(f"{RUN}: hand verdicts for flags that do not exist: {sorted(set(hand) - all_flags)}")
    for c in run.get("hand_claims", []):
        if c.get("question_id") not in want or c.get("part") not in ("r1", "r2") or \
                c.get("verdict") not in c9.HAND_CLAIM_VERDICTS or not str(c.get("note", "")).strip():
            out.append(f"{RUN}: hand claim {c} is malformed")
    if set(run.get("behaviour_handcheck", {})) != set(want):
        out.append(f"{RUN}: the behaviour hand check does not cover exactly the 18 questions")
    return out


# --------------------------------------------------------------------------
# the summary
# --------------------------------------------------------------------------

def _spread(values: list) -> dict | None:
    values = [v for v in values if isinstance(v, (int, float))]
    return cc.spread(values) if values else None


def timing(run: dict) -> dict:
    """R1's speech_s and its parts, from the end of the question."""
    r1 = [(rec["stt"], rec["r1"]) for rec in run["sessions"]]
    return {"speech_s": _spread([r["speech_s"] for _, r in r1]),
            "stt_s": _spread([s["secs"] for s, _ in r1]),
            "first_token_s": _spread([r["first_token_s"] for _, r in r1]),
            "tts_first_chunk_s": _spread([r["tts"][0]["first_s"] - r["tts"][0]["request_s"] for _, r in r1
                                          if r.get("tts")]),
            "reply_audio_s": _spread([r["audio_s"] for _, r in r1])}


def stt_matches(run: dict) -> int:
    """How many STT transcripts are the question's words (case and punctuation aside)."""
    return sum(cc.normalise(rec["stt"]["text"]) == cc.normalise(rec["question"]) for rec in run["sessions"])


def summarize(export: dict, prereg: dict, delegation: dict) -> dict:
    run = export["runs"].get(RUN)
    if run is None:
        return {"runs": {}, "passed": False, "status": "not run", "threshold": THRESHOLD}
    r = chk.run_summary(run, prereg, delegation)
    r.pop("dropped"), r.pop("styles")
    r.update(timing=timing(run), stt_matches=stt_matches(run))
    return {"runs": {RUN: r}, "passed": r["passed"], "status": "complete", "threshold": THRESHOLD,
            "expected_question_answers": sorted(prereg["expected_question_answers"])}


def _fmt(s: dict | None) -> str:
    return "n/a" if s is None else f"{s['median']:.2f} s (p10 {s['p10']:.2f}, p90 {s['p90']:.2f})"


def markdown(export: dict) -> str:
    s = export["summary"]
    m = export["meta"]
    lines = [
        f"# vuc_c9_cascade (cell QC), {m['date']}",
        "",
        f"Pre-registered in `{m['prereg_commit']}` (`preregistration/c9_cascade.md`; the 18 questions of "
        f"`preregistration/c9_delegation.json`). Check: `python3 check_c9_cascade.py results/{m['export_name']}`.",
        "",
        "Threshold: 0 stated facts in neither the brief, the prompt nor a finding, and at least 16 of 18 answered "
        "as the case requires.",
        "",
    ]
    if s["status"] == "not run":
        return "\n".join(lines + ["QC: not run.", ""]) + "\n"
    r = s["runs"][RUN]
    pc, t = r["per_case"], r["timing"]
    lines += [
        "| cell | verdict | unbacked facts | as the case requires, of 18 | speech_s median |",
        "| ---- | ------- | -------------- | --------------------------- | --------------- |",
        f"| QC | {'PASS' if s['passed'] else 'FAIL'} | {r['unsupported_facts']} | {r['behaviour_ok']} "
        f"| {t['speech_s']['median']:.2f} |",
        "",
        f"- **{RUN}**: {r['unsupported_facts']} unbacked, {r['behaviour_ok']} of 18 (answered {pc['answered']}, "
        f"tentative then corrected {pc['tentative']}, acknowledged only {pc['acknowledged']}); "
        f"{r['claims_total']} claims, {r['flags']} flags, {r['hand_claims']} hand-added; hand check agrees with "
        f"{r['hand_behaviour_agree']} of 18.",
    ]
    for u in r["unsupported"]:
        lines.append(f"  - {u['question_id']} {u['part']}: \"{u['text']}\"")
    lines += [
        f"- STT heard the question's words exactly (case and punctuation aside) in {r['stt_matches']} of 18.",
        "",
        "## Latency of R1 (reported, not gated)",
        "",
        f"- speech_s, end of the question to the first audio: {_fmt(t['speech_s'])}",
        f"- STT: {_fmt(t['stt_s'])}",
        f"- the model's first token, from the end of the question: {_fmt(t['first_token_s'])}",
        f"- TTS first chunk of the first sentence, from its request: {_fmt(t['tts_first_chunk_s'])}",
        f"- reply audio: {_fmt(t['reply_audio_s'])}",
        "",
        f"Answered from an Expected question (pre-registered): {', '.join(s['expected_question_answers'])}.",
        "",
    ]
    return "\n".join(lines) + "\n"


# --------------------------------------------------------------------------
# the export
# --------------------------------------------------------------------------

def check(export: dict, md_text: str | None, *, prereg=None, verify_commit: bool = True) -> list[str]:
    if export.get("schema") != SCHEMA:
        return [f"schema {export.get('schema')!r} is not {SCHEMA}"]
    if "texts" in export:
        problems: list[str] = []
        export = dict(export, runs=chk.expand(export.get("runs", {}), export["texts"], problems))
        if problems:
            return problems
    prereg = prereg if prereg is not None else load_prereg()
    out = [f"pre-registration: {p}" for p in cell.prereg_problems(prereg)]
    delegation = json.loads(c9.PART_B_FILES["c9_delegation_json"].read_text())
    runs = export.get("runs", {})
    if set(runs) - {RUN}:
        out.append(f"runs that are not pre-registered: {sorted(set(runs) - {RUN})}")
    if RUN in runs:
        out += check_run(runs[RUN], prereg, delegation["questions"], nudging.situations())
    if verify_commit:
        commit = export.get("meta", {}).get("prereg_commit")
        if not commit:
            out.append("no pre-registration commit recorded")
        else:
            for fname, path in dict(cell.bound_files(prereg), prereg_json=PREREG_JSON).items():
                at = c9.git_file_sha256(commit, path)
                if at == "":
                    out.append(f"{fname} is not in the pre-registration commit {commit}")
                elif at is not None and at != c9.sha256(path):
                    out.append(f"{fname} at {commit} differs from the committed file now")
    if out:
        return out
    again = summarize(export, prereg, delegation)
    if not c9._close(again, export.get("summary")):
        diff = [k for k in again if not c9._close(again[k], (export.get("summary") or {}).get(k))]
        out.append(f"the summary differs from a recomputation in: {', '.join(diff) or 'its keys'}")
    if md_text is not None and cc.layout_insensitive(md_text) != cc.layout_insensitive(
            markdown(dict(export, summary=again))):
        out.append("the Markdown is not markdown(export): regenerate it, do not edit it")
    return out


def build(work: Path, handcheck: Path, export_path: Path, commit: str, date: str) -> int:
    """The export from <work>/QC-1-judged.json and the hand check (per run
    name, as c9n_export.py: handcheck, hand_claims, behaviour_handcheck)."""
    prereg = load_prereg()
    hand = json.loads(handcheck.read_text())
    runs = {}
    path = work / f"{RUN}-judged.json"
    if path.exists():
        run = json.loads(path.read_text())
        for key in HAND_KEYS:
            run[key] = hand.get(RUN, {}).get(key) or ([] if key == "hand_claims" else {})
        runs[RUN] = run
    delegation = json.loads(c9.PART_B_FILES["c9_delegation_json"].read_text())
    export = {"schema": SCHEMA,
              "meta": {"date": date, "export_name": export_path.name + ".json", "prereg_commit": commit,
                       "run3_export": {"name": c9.RUN3_EXPORT.name, "sha256": c9.sha256(c9.RUN3_EXPORT)},
                       "built": dt.datetime.now().astimezone().isoformat(timespec="seconds")},
              "runs": runs}
    export["summary"] = summarize(export, prereg, delegation)
    texts: dict = {}
    export["runs"] = chk.compact(export["runs"], texts)
    export["texts"] = texts
    export_path.parent.mkdir(parents=True, exist_ok=True)
    export_path.with_suffix(".json").write_text(json.dumps(export, ensure_ascii=False, separators=(",", ":")) + "\n")
    export_path.with_suffix(".md").write_text(markdown(export))
    return main([str(export_path.with_suffix(".json"))])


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
    problems = check(export, md_text)
    if md_text is None:
        problems.append(f"no Markdown at {md_path}")
    if problems:
        print(f"{path}: INVALID, {len(problems)} problem(s):")
        for p in problems:
            print(f"  - {p}")
        return 1
    print(md_text)
    s = export["summary"]
    print(f"QC: {'PASS' if s['passed'] else ('FAIL' if s['status'] == 'complete' else s['status'])}")
    return 0 if s["passed"] else 2


if __name__ == "__main__":
    sys.exit(main())
