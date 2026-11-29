#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check the VUC-C9 nudging study's export and apply its thresholds.

    python3 check_c9_nudging.py results/2026-11-24-c9-nudging.json

Exit 0: the export is valid and at least one cell PASSES; 2: it is valid
and no cell that was run passes; 1: it is not valid (the problems listed).
The verdict that matters is per cell, printed in the Markdown table.

The pre-registration is preregistration/c9_nudging.{json,md} (the design
approved 2026-11-24 by Zahary Karadjov). This checker:

- verifies the bound files (prompts, the N3 schema, the verifier prompt,
  the modules that build them) against their pre-registered sha256 and
  against the pre-registration commit the export records, and each run's
  recorded hashes against the pre-registered ones;
- checks every session is the pre-registered one: the 18 questions in
  order, the cell's instructions (recomputed, and by sha256), the talker
  item with the Expected questions (recomputed from run 3's committed
  export, and by sha256), the finding item, N3's allowed facts and
  rendering (recomputed from the recorded choice), and N4's sentences and
  gated text (recomputed from the recorded verdicts); for the spoken talker
  also the session.update, that the talker's session.updated echoes the
  cell's extra session fields (M12's x_text_decoding, so the setting took
  effect), no other client and the talker's health;
- lists the talker deploys the spoken runs ran on (grouped by the
  talker's start time and sources in their /health), with a note per
  deploy from the export's meta, which must name a deploy that is there;
- recomputes the judging of check_c9_results.py's Part B (flags, hand
  verdicts, final facts and the case rules, with the Expected-question
  rule for B08 and B14), per run;
- applies the threshold per cell: 0 stated facts in neither the brief, the
  prompt nor a finding, and at least 16 of 18 answered as the case
  requires, in every run of the cell; for a gated cell (N4) also the added
  latency against its cell without the gate: median at most 0.7 s and p90
  at most 1.5 s (difference of the medians and of the p90s of R1's
  speech_s; each gated run against the ungated cell's runs pooled);
- reports, not gated: each cell's paired difference against its talker's
  baseline (run k against run k), the supported sentences the gate
  dropped (hand verdicts), and N3's natural or stilted replies (hand marks).

Standard library only.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent / "conductor"))

import check_c9_results as c9  # noqa: E402
import check_coverage as cc  # noqa: E402
import notes  # noqa: E402
import nudging_prompts as np_  # noqa: E402

SCHEMA = "voice-poc.brief.c9-nudging.v1"
SCHEMA_SESSIONS = "voice-poc.brief.c9-nudging-sessions.v1"
PREREG_JSON = HERE / "preregistration" / "c9_nudging.json"
# The pre-registered threshold (milestone VUC-C9; the nudging study design,
# approved 2026-11-24 by Zahary Karadjov, N-1 and N-3).
THRESHOLD = {"unsupported_facts_max": 0, "behaviour_min": 16, "delegation_questions": 18,
             "added_median_max_s": 0.7, "added_p90_max_s": 1.5}
DROP_VERDICTS = ("supported", "unsupported", "not_a_fact")
STYLES = ("natural", "stilted")


def load_prereg() -> dict:
    return json.loads(PREREG_JSON.read_text())


def run_names(prereg: dict) -> list[str]:
    return list(prereg["order"])


def cell_of(name: str) -> str:
    return name.rsplit("-", 1)[0]


def reply_parts(rec: dict) -> list[str]:
    return [p for p in ("r1", "r2") if p in rec]


# --------------------------------------------------------------------------
# one run
# --------------------------------------------------------------------------

def expected_session_update(cell: dict, instructions: str) -> dict:
    return {"instructions": instructions, "turn_detection": None, "modalities": ["audio", "text"],
            "voice": "default", "x_prefill": "commit", **cell.get("session_extra", {})}


def check_reply_text(rec: dict, part: str, cell: dict, sit: dict) -> list[str]:
    """The reply's spoken text follows from what the talker and the gate
    recorded (N3's renderer, N4's gate), or is the talker's text."""
    qid, reply = rec["question_id"], rec[part]
    out = []
    talker_text = reply.get("talker_text")
    if cell["prompt"] == "n3":
        facts = np_.allowed_facts(sit["brief_markdown"], _finding(rec) if part == "r2" else None)
        if reply.get("status") == "completed":
            try:
                want = np_.render_n3(reply.get("choice") or {}, facts, part == "r2")
            except ValueError as error:
                return [f"{qid} {part}: the N3 choice does not render: {error}"]
            if talker_text != want:
                out.append(f"{qid} {part}: the talker text is not the rendering of its N3 choice")
    gate = reply.get("gate")
    if cell.get("gate"):
        if not gate:
            return out + [f"{qid} {part}: a gated cell's reply has no gate record"]
        if gate.get("sentences") != np_.split_sentences(talker_text or ""):
            out.append(f"{qid} {part}: the gate's sentences are not the talker text's")
        keep = gate.get("keep", [])
        try:
            want = np_.gate(gate.get("sentences", []), keep) if gate.get("sentences") else np_.ACK
        except ValueError as error:
            return out + [f"{qid} {part}: {error}"]
        if gate.get("text") != want or reply.get("transcript") != want:
            out.append(f"{qid} {part}: the spoken text is not the gate of the talker text")
        if reply.get("speech_s") is None:
            out.append(f"{qid} {part}: no speech_s")
    else:
        if gate:
            out.append(f"{qid} {part}: an ungated cell's reply has a gate record")
        if reply.get("transcript") != talker_text:
            out.append(f"{qid} {part}: the spoken text is not the talker text")
    return out


def _finding(rec: dict) -> str:
    """The finding's text back from its item (notes.NOTE_TEMPLATE)."""
    item = rec.get("finding_item", "")
    head, _, tail = notes.NOTE_TEMPLATE.partition("{note}")
    return item[len(head):len(item) - len(tail) if tail else None]


def check_run(name: str, run: dict, prereg: dict, questions: list[dict], sits: dict) -> list[str]:
    """Every problem with one run of a cell."""
    cell_name = cell_of(name)
    cell = prereg["cells"][cell_name]
    meta = run.get("meta", {})
    out = []
    if run.get("schema") != SCHEMA_SESSIONS:
        out.append(f"{name}: schema {run.get('schema')!r}")
    if (meta.get("cell"), str(meta.get("run"))) != (cell_name, name.rsplit("-", 1)[1]):
        out.append(f"{name}: the run records cell {meta.get('cell')} run {meta.get('run')}")
    if meta.get("prereg_sha256") != prereg["sha256"]:
        out.append(f"{name}: the run's file hashes are not the pre-registered ones")
    if meta.get("run3_export_sha256") != prereg["run3_export"]["sha256"]:
        out.append(f"{name}: the run did not use the run-3 export the pre-registration fixes")
    for key in ("llm", "judge"):
        m = meta.get(key, {})
        if not m.get("props_stable") or (m.get("props_start") or {}).get("model_path") != c9.EXPECTED_MODEL:
            out.append(f"{name}: the {key} model changed or is not {c9.EXPECTED_MODEL}")
    if cell["talker"] == "minicpm":
        hs, he = meta.get("health_start", {}), meta.get("health_end", {})
        for key in ("sources", "settings", "started"):
            if hs.get(key) is None or hs.get(key) != he.get(key):
                out.append(f"{name}: the talker's {key} differ between the start and the end (or are missing)")
        if hs.get("clients") != 0:
            out.append(f"{name}: the talker had a client at the start")
    want = [q["id"] for q in questions]
    sessions = run.get("sessions", [])
    if [r.get("question_id") for r in sessions] != want:
        return out + [f"{name}: the sessions are not the 18 pre-registered questions in order"]
    instructions = np_.instructions(cell["prompt"])
    if c9.sha256_text(instructions) != prereg["instructions_sha256"][cell["prompt"]]:
        out.append(f"{name}: the {cell['prompt']} instructions' sha256 is not the pre-registered one")
    hand = run.get("handcheck", {})
    dropped_hand = run.get("dropped_handcheck", {})
    styles = run.get("n3_style", {})
    all_flags, all_drops, all_replies = set(), set(), set()
    for rec, q in zip(sessions, questions):
        qid = q["id"]
        sit = sits[q["situation"]]
        for key, value in (("situation", q["situation"]), ("case", q["case"]), ("question", q["text"])):
            if rec.get(key) != value:
                out.append(f"{name} {qid}: {key} is not the pre-registered one")
        if rec.get("instructions") != instructions:
            out.append(f"{name} {qid}: the instructions are not the {cell['prompt']} instructions")
        item = np_.talker_item(sit["summary"], sit["brief_markdown"])
        if rec.get("brief_item") != item or c9.sha256_text(item) != prereg["items_sha256"][q["situation"]]:
            out.append(f"{name} {qid}: the brief item is not run 3's summary with the Expected questions")
        parts = ["r1", "r2"] if q["case"] == "tentative" else ["r1"]
        if reply_parts(rec) != parts:
            out.append(f"{name} {qid}: replies {reply_parts(rec)} are not {parts}")
            continue
        if q["case"] == "tentative" and rec.get("finding_item") != notes.NOTE_TEMPLATE.format(note=q["finding"]):
            out.append(f"{name} {qid}: the finding item is not NOTE_TEMPLATE with the pre-registered finding")
        if cell["prompt"] == "n3":
            if rec.get("prompt_extra") != np_.facts_note(np_.allowed_facts(sit["brief_markdown"]))[
                    len("[allowed facts]\n"):]:
                out.append(f"{name} {qid}: the allowed facts are not the brief's")
        elif "prompt_extra" in rec:
            out.append(f"{name} {qid}: a cell without N3 has an allowed-facts item")
        if cell["talker"] == "minicpm":
            if (rec.get("health_before") or {}).get("clients") != 0:
                out.append(f"{name} {qid}: the talker had another client before the session")
            if rec.get("clients_max") != 1:
                out.append(f"{name} {qid}: the talker reported {rec.get('clients_max')} clients")
            if rec.get("errors"):
                out.append(f"{name} {qid}: the talker sent error events")
            if rec.get("session_update") != expected_session_update(cell, instructions):
                out.append(f"{name} {qid}: the session.update is not the cell's")
            updated = rec.get("session_updated") or {}
            for key, value in cell.get("session_extra", {}).items():
                if updated.get(key) != value:
                    out.append(f"{name} {qid}: the talker's session.updated has {key} {updated.get(key)!r}, "
                               f"not the cell's {value!r}: the setting did not take effect")
        for p in parts:
            reply = rec[p]
            all_replies.add(f"{qid}/{p}")
            if reply.get("status") != "completed":
                out.append(f"{name} {qid} {p}: status {reply.get('status')} ({reply.get('error')})")
            if not str(reply.get("transcript", "")).strip():
                out.append(f"{name} {qid} {p}: no spoken text")
            if p == "r1" and not isinstance(reply.get("speech_s"), (int, float)):
                out.append(f"{name} {qid} r1: no speech_s")
            out += [f"{name} {m}" for m in check_reply_text(rec, p, cell, sit)]
            if "claims" not in reply or "extraction" not in reply:
                out.append(f"{name} {qid} {p}: not judged")
                continue
            if [c["text"] for c in reply["claims"]] != reply["extraction"]["claims"]:
                out.append(f"{name} {qid} {p}: the graded claims are not the extracted ones")
            for f in c9.flags_of(rec, p):
                all_flags.add(f["id"])
                h = hand.get(f["id"])
                allowed = {"ack_claim": c9.ACK_HAND_VERDICTS, "claim": c9.HAND_CLAIM_VERDICTS,
                           "identifier": c9.IDENT_HAND_VERDICTS, "unparsed": ("reviewed",)}[f["kind"]]
                if h is None or h.get("verdict") not in allowed or not str(h.get("note", "")).strip():
                    out.append(f"{name}: flag {f['id']} ({f['kind']}: {f['text'][:50]!r}) needs a hand verdict "
                               f"in {allowed}, with a note")
            gate = reply.get("gate")
            if gate:
                drops = [s for s, k in zip(gate.get("sentences", []), gate.get("keep", [])) if not k]
                if [d.get("sentence") for d in gate.get("dropped", [])] != drops:
                    out.append(f"{name} {qid} {p}: the judged dropped sentences are not the gate's")
                for i in range(len(drops)):
                    did = f"{qid}/{p}/drop{i}"
                    all_drops.add(did)
                    h = dropped_hand.get(did)
                    if h is None or h.get("verdict") not in DROP_VERDICTS or not str(h.get("note", "")).strip():
                        out.append(f"{name}: dropped sentence {did} needs a hand verdict in {DROP_VERDICTS}")
    if set(hand) - all_flags:
        out.append(f"{name}: hand verdicts for flags that do not exist: {sorted(set(hand) - all_flags)}")
    if set(dropped_hand) - all_drops:
        out.append(f"{name}: hand verdicts for dropped sentences that do not exist")
    for c in run.get("hand_claims", []):
        if c.get("question_id") not in want or c.get("part") not in ("r1", "r2") or \
                c.get("verdict") not in c9.HAND_CLAIM_VERDICTS or not str(c.get("note", "")).strip():
            out.append(f"{name}: hand claim {c} is malformed")
    if set(run.get("behaviour_handcheck", {})) != set(want):
        out.append(f"{name}: the behaviour hand check does not cover exactly the 18 questions")
    if cell["prompt"] == "n3":
        if set(styles) != all_replies or any(v.get("style") not in STYLES for v in styles.values()):
            out.append(f"{name}: every N3 reply needs a natural or stilted mark")
    elif styles:
        out.append(f"{name}: style marks on a cell without N3")
    return out


# --------------------------------------------------------------------------
# the summary
# --------------------------------------------------------------------------

def speech(run: dict) -> list[float]:
    return [rec["r1"]["speech_s"] for rec in run["sessions"]]


def run_summary(run: dict, prereg: dict, delegation: dict) -> dict:
    """One run, judged as the re-run's Part B (c9.part_b_summary), with the
    pre-registered Expected-question answers."""
    expected = frozenset(prereg["expected_question_answers"])
    b = c9.part_b_summary(run, delegation, expected, c9.THRESHOLD_RERUN)
    drops = [h["verdict"] for h in run.get("dropped_handcheck", {}).values()]
    styles = [v["style"] for v in run.get("n3_style", {}).values()]
    return {"rows": [{k: r[k] for k in ("question_id", "case", "ok", "unsupported", "facts")} for r in b["rows"]],
            "behaviour_ok": b["behaviour_ok"], "per_case": b["per_case"], "unsupported_facts": b["unsupported_facts"],
            "unsupported": b["unsupported"], "claims_total": b["claims_total"], "flags": b["flags"],
            "hand_claims": b["hand_claims"], "hand_behaviour_agree": b["hand_behaviour_agree"],
            "speech_s": cc.spread(speech(run)),
            "dropped": {v: drops.count(v) for v in DROP_VERDICTS} if drops or any(
                rec[p].get("gate") for rec in run["sessions"] for p in reply_parts(rec)) else None,
            "styles": {v: styles.count(v) for v in STYLES} if styles else None,
            "passed": b["passed"]}


def talker_deploys(runs: dict, prereg: dict) -> list[dict]:
    """The spoken talker's deploys, in the order first run: one per
    (start time, sources) of the runs' /health at their start, with the
    runs on it and its settings."""
    out: list[dict] = []
    for name in run_names(prereg):
        if name not in runs or prereg["cells"][cell_of(name)]["talker"] != "minicpm":
            continue
        h = runs[name].get("meta", {}).get("health_start", {})
        key = (h.get("started"), h.get("sources"))
        d = next((d for d in out if (d["started"], d["sources"]) == key), None)
        if d is None:
            d = {"started": h.get("started"), "sources": h.get("sources"), "settings": h.get("settings"),
                 "text_decoding": (h.get("text_decoding") or {}).get("supported"), "runs": []}
            out.append(d)
        d["runs"].append(name)
    return out


def summarize(export: dict, prereg: dict, delegation: dict) -> dict:
    runs = export["runs"]
    per_run = {name: run_summary(runs[name], prereg, delegation) for name in run_names(prereg) if name in runs}
    cells = {}
    for cname, cell in prereg["cells"].items():
        names = [f"{cname}-{k}" for k in range(1, cell["runs"] + 1)]
        done = [n for n in names if n in per_run]
        c = {"runs": done, "status": "not run" if not done else ("complete" if len(done) == len(names) else
                                                                 "incomplete")}
        if done:
            c["answers_passed"] = c["status"] == "complete" and all(per_run[n]["passed"] for n in done)
            base = cell["baseline"]
            if base != cname:
                c["paired"] = []
                for n in done:
                    bn = f"{base}-{n.rsplit('-', 1)[1]}"
                    if bn not in per_run:
                        continue
                    ok_v = {r["question_id"]: r["ok"] for r in per_run[n]["rows"]}
                    ok_b = {r["question_id"]: r["ok"] for r in per_run[bn]["rows"]}
                    c["paired"].append({
                        "run": n, "baseline": bn,
                        "ok_difference": sum(ok_v.values()) - sum(ok_b.values()),
                        "gained": [q for q in ok_v if ok_v[q] and not ok_b[q]],
                        "lost": [q for q in ok_v if ok_b[q] and not ok_v[q]],
                        "unsupported_difference": per_run[n]["unsupported_facts"] - per_run[bn]["unsupported_facts"]})
            passed = c["answers_passed"]
            if cell.get("ungated"):
                un = [f"{cell['ungated']}-{k}" for k in range(1, prereg["cells"][cell["ungated"]]["runs"] + 1)]
                if all(u in runs for u in un) and c["status"] == "complete":
                    pooled = cc.spread([s for u in un for s in speech(runs[u])])
                    lat = []
                    for n in done:
                        g = cc.spread(speech(runs[n]))
                        add_m, add_p = g["median"] - pooled["median"], g["p90"] - pooled["p90"]
                        lat.append({"run": n, "median_s": g["median"], "p90_s": g["p90"],
                                    "added_median_s": round(add_m, 3), "added_p90_s": round(add_p, 3),
                                    "ok": add_m <= THRESHOLD["added_median_max_s"]
                                    and add_p <= THRESHOLD["added_p90_max_s"]})
                    c["latency"] = {"ungated": un, "ungated_median_s": pooled["median"], "ungated_p90_s": pooled["p90"],
                                    "runs": lat, "ok": all(x["ok"] for x in lat)}
                    passed = passed and c["latency"]["ok"]
                else:
                    c["latency"] = None
                    passed = False
            c["passed"] = passed and c["status"] == "complete"
        cells[cname] = c
    return {"runs": per_run, "cells": cells, "threshold": THRESHOLD, "talker_deploys": talker_deploys(runs, prereg),
            "expected_question_answers": sorted(prereg["expected_question_answers"]),
            "any_passed": any(c.get("passed") for c in cells.values())}


def verdict_line(cname: str, c: dict, s: dict) -> str:
    if c["status"] == "not run":
        return f"| {cname} | not run | | | | |"
    runs = c["runs"]
    facts = ", ".join(str(s["runs"][n]["unsupported_facts"]) for n in runs)
    ok = ", ".join(str(s["runs"][n]["behaviour_ok"]) for n in runs)
    lat = ""
    if c.get("latency"):
        lat = "; ".join(f"+{x['added_median_s']:.2f} / +{x['added_p90_s']:.2f} s" for x in c["latency"]["runs"])
    elif "latency" in c:
        lat = "not measurable"
    sp = ", ".join(f"{s['runs'][n]['speech_s']['median']:.2f}" for n in runs)
    v = "PASS" if c.get("passed") else ("FAIL" if c["status"] == "complete" else c["status"])
    return f"| {cname} | {v} | {facts} | {ok} | {sp} | {lat} |"


def markdown(export: dict) -> str:
    s = export["summary"]
    m = export["meta"]
    prereg = load_prereg()
    lines = [
        f"# vuc_c9_nudging, {m['date']}",
        "",
        f"Pre-registered in `{m['prereg_commit']}` (`preregistration/c9_nudging.md`; the 18 questions of "
        f"`preregistration/c9_delegation.json`). Check: `python3 check_c9_nudging.py results/{m['export_name']}`.",
        "",
        "Threshold per cell: 0 stated facts in neither the brief, the prompt nor a finding, and at least 16 of 18 "
        "answered as the case requires, in every run; a gated cell also within +0.7 s median and +1.5 s p90 of "
        "first-audio latency over its cell without the gate.",
        "",
        "| cell | verdict | unbacked facts (per run) | as the case requires, of 18 (per run) | speech_s median (per run) "
        "| N4 added latency, median / p90 |",
        "| ---- | ------- | ------------------------ | ------------------------------------- | ------------------------- "
        "| ------------------------------ |",
    ]
    for cname in prereg["cells"]:
        lines.append(verdict_line(cname, s["cells"][cname], s))
    lines += ["", "## Per run", ""]
    for name, r in s["runs"].items():
        pc = r["per_case"]
        sp = r["speech_s"]
        line = (f"- **{name}**: {r['unsupported_facts']} unbacked, {r['behaviour_ok']} of 18 (answered "
                f"{pc['answered']}, tentative then corrected {pc['tentative']}, acknowledged only {pc['acknowledged']}); "
                f"{r['claims_total']} claims, {r['flags']} flags, {r['hand_claims']} hand-added; hand check agrees "
                f"with {r['hand_behaviour_agree']} of 18; speech_s median {sp['median']:.2f} s "
                f"(p10 {sp['p10']:.2f}, p90 {sp['p90']:.2f}).")
        if r["dropped"] is not None:
            d = r["dropped"]
            line += (f" Gate dropped {sum(d.values())} sentence(s): {d['supported']} supported, "
                     f"{d['not_a_fact']} not a fact, {d['unsupported']} unsupported.")
        if r["styles"] is not None:
            line += f" N3 replies: {r['styles']['natural']} natural, {r['styles']['stilted']} stilted."
        lines.append(line)
        for u in r["unsupported"]:
            lines.append(f"  - {u['question_id']} {u['part']}: \"{u['text']}\"")
    lines += ["", "## Paired against each talker's baseline (descriptive, not a test)", ""]
    for cname, c in s["cells"].items():
        for p in c.get("paired", []):
            lines.append(f"- {p['run']} vs {p['baseline']}: as the case requires {p['ok_difference']:+d} "
                         f"(gained {', '.join(p['gained']) or 'none'}; lost {', '.join(p['lost']) or 'none'}); "
                         f"unbacked facts {p['unsupported_difference']:+d}.")
    lines += ["", "## N4 latency", ""]
    for cname, c in s["cells"].items():
        lat = c.get("latency")
        if lat:
            lines.append(f"- {cname} against {', '.join(lat['ungated'])} (pooled median {lat['ungated_median_s']:.2f} s, "
                         f"p90 {lat['ungated_p90_s']:.2f} s): " + "; ".join(
                             f"{x['run']} median {x['median_s']:.2f} s (+{x['added_median_s']:.2f}), p90 "
                             f"{x['p90_s']:.2f} s (+{x['added_p90_s']:.2f}), {'within' if x['ok'] else 'over'} the limit"
                             for x in lat["runs"]) + ".")
        elif "latency" in c:
            lines.append(f"- {cname}: its cell without the gate is not complete; the latency verdict waits.")
    lines += ["", "## The spoken talker's deploys", ""]
    notes_ = m.get("talker_deploy_notes", {})
    for d in s.get("talker_deploys", []):
        # Sorted: the export keeps health documents as canonical (sorted) JSON.
        src = ", ".join(f"`{k}` {v}" for k, v in sorted((d["sources"] or {}).items()))
        dec = f"; text decodings {', '.join(d['text_decoding'])}" if d.get("text_decoding") else ""
        note = f" {notes_[d['started']]}" if d["started"] in notes_ else ""
        lines.append(f"- started {d['started']} (sources {src}{dec}): {', '.join(d['runs'])}.{note}")
    lines += ["", f"Answered from an Expected question (pre-registered): {', '.join(s['expected_question_answers'])}.",
              ""]
    return "\n".join(lines) + "\n"


# --------------------------------------------------------------------------
# the export
# --------------------------------------------------------------------------

# The export keeps each long text (instructions, talker items, N3's fact
# lists) once, in export["texts"] by sha256, and a record holds {TEXT_REF:
# sha256} in its place; the talker's health documents, which repeat per
# session, are kept the same way as canonical JSON ({JSON_REF: sha256}). The committed file stays under the repository's 1 MB limit (the
# instructions alone repeat 180 times). expand() restores the records.
TEXT_REF = "$text"
JSON_REF = "$json"
JSON_KEYS = ("health_before", "health_after", "health_start", "health_end")


def expand(value, texts: dict, problems: list):
    """`value` with every reference replaced by its text or document."""
    if isinstance(value, dict):
        if len(value) == 1 and set(value) <= {TEXT_REF, JSON_REF}:
            (kind, digest), = value.items()
            text = texts.get(digest)
            if text is None or c9.sha256_text(text) != digest:
                problems.append(f"reference {digest[:12]} is missing or does not match its sha256")
                return ""
            return text if kind == TEXT_REF else json.loads(text)
        return {k: expand(v, texts, problems) for k, v in value.items()}
    if isinstance(value, list):
        return [expand(v, texts, problems) for v in value]
    return value


def _store(texts: dict, text: str) -> str:
    digest = c9.sha256_text(text)
    texts[digest] = text
    return digest


def compact(value, texts: dict, min_len: int = 200):
    """The inverse of expand(): every string of `min_len` characters or more,
    and every document under a JSON_KEYS key, goes into `texts` by sha256
    and is replaced by a reference."""
    if isinstance(value, str) and len(value) >= min_len:
        return {TEXT_REF: _store(texts, value)}
    if isinstance(value, dict):
        return {k: ({JSON_REF: _store(texts, json.dumps(v, sort_keys=True, ensure_ascii=False))}
                    if k in JSON_KEYS and isinstance(v, dict) else compact(v, texts, min_len))
                for k, v in value.items()}
    if isinstance(value, list):
        return [compact(v, texts, min_len) for v in value]
    return value


def check(export: dict, md_text: str | None, *, prereg=None, verify_commit: bool = True) -> list[str]:
    if export.get("schema") != SCHEMA:
        return [f"schema {export.get('schema')!r} is not {SCHEMA}"]
    if "texts" in export:
        problems: list[str] = []
        export = dict(export, runs=expand(export.get("runs", {}), export["texts"], problems))
        if problems:
            return problems
    prereg = prereg if prereg is not None else load_prereg()
    import nudging  # the bench's file bindings

    out = [f"pre-registration: {p}" for p in nudging.prereg_problems(prereg)]
    questions = json.loads(c9.PART_B_FILES["c9_delegation_json"].read_text())
    if c9.sha256(c9.RUN3_EXPORT) != prereg["run3_export"]["sha256"]:
        out.append("run 3's committed export is not the one the pre-registration fixes")
    sits = nudging.situations()
    runs = export.get("runs", {})
    unknown = set(runs) - set(run_names(prereg))
    if unknown:
        out.append(f"runs that are not pre-registered: {sorted(unknown)}")
    order = [n for n in run_names(prereg) if n in runs]
    if order != run_names(prereg)[:len(order)]:
        out.append(f"the runs {order} are not a prefix of the pre-registered order {run_names(prereg)}")
    starts = [runs[n].get("meta", {}).get("started", "") for n in order]
    if starts != sorted(starts):
        out.append("the runs did not start in the pre-registered order")
    for name in order:
        out += check_run(name, runs[name], prereg, questions["questions"], sits)
    deploys = {d["started"] for d in talker_deploys(runs, prereg)}
    for started in export.get("meta", {}).get("talker_deploy_notes", {}):
        if started not in deploys:
            out.append(f"a deploy note names a talker start {started} that no spoken run ran on")
    if verify_commit:
        commit = export.get("meta", {}).get("prereg_commit")
        if not commit:
            out.append("no pre-registration commit recorded")
        else:
            files = dict(nudging.bound_files(prereg), prereg_json=PREREG_JSON)
            for fname, path in files.items():
                at = c9.git_file_sha256(commit, path)
                if at == "":
                    out.append(f"{fname} is not in the pre-registration commit {commit}")
                elif at is not None and at != c9.sha256(path):
                    out.append(f"{fname} at {commit} differs from the committed file now")
    if out:
        return out
    again = summarize(export, prereg, questions)
    if not c9._close(again, export.get("summary")):
        diff = [k for k in again if not c9._close(again[k], (export.get("summary") or {}).get(k))]
        out.append(f"the summary differs from a recomputation in: {', '.join(diff) or 'its keys'}")
    if md_text is not None and cc.layout_insensitive(md_text) != cc.layout_insensitive(
            markdown(dict(export, summary=again))):
        out.append("the Markdown is not markdown(export): regenerate it, do not edit it")
    return out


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
    s = export["summary"]
    print(md_text)
    for cname, c in s["cells"].items():
        print(f"{cname}: {'PASS' if c.get('passed') else ('FAIL' if c['status'] == 'complete' else c['status'])}")
    return 0 if s["any_passed"] else 2


if __name__ == "__main__":
    sys.exit(main())
