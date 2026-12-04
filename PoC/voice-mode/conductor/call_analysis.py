# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""One staged call's record, as a report to read afterwards (the operator's
request of 2026-11-26, item 3: "so we can analyze how things are working /
what went wrong").

    call_analysis.py <records>/<call-id> [--out report.md]

From call.json (call_record.py) and, when present, verdict.md:

- Turns: per user turn, where the time from the end of speech to the first
  audible reply went: turn detection (VAD pause and Smart Turn), the commit
  to the talker, the talker's first audio, and the pacing to audible.
- Playback (the blips): the talker's pace and late chunks, the server
  player's stalls mid-reply, the page player's underruns and lead, and the
  WebSocket's round trip and frame jitter.
- Thinking assistant: each request, how long it took, a finding or
  nothing, and how long a finding waited to be spoken.
- Facts against the brief: numbers and identifiers the agent said that
  neither the brief nor a finding holds, to check by hand (a heuristic: a
  flagged fact may be a paraphrase; an unflagged one may still be wrong).
- Hosts: the load samples taken during the call.
- Verdict: the thinking assistant's verdict.md against the decisions the
  conductor recorded.

Times are on the call's one clock (call_record.py: seconds since the record
opened). It reads the record only and runs anywhere Python 3.11 does.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path


def _trace(rec):
    return rec.get("trace") or []


def _first(trace, stage, turn=None, after=None, **match):
    for e in trace:
        if e.get("stage") != stage or (turn is not None and e.get("turn") != turn):
            continue
        if after is not None and e["t"] < after:
            continue
        if all(e.get(k) == v for k, v in match.items()):
            return e
    return None


def _diff(a, b):
    return None if a is None or b is None else b - a


def turn_breakdown(rec) -> list[dict]:
    """Per user turn: end of speech -> turn end -> commit -> talker response -> first chunk -> audible."""
    trace = _trace(rec)
    # An inbox call's reset items count their turns from 1 again: a turn is (item, turn).
    turns = sorted({(e.get("item") or 0, e["turn"]) for e in trace
                    if e.get("stage") == "turn_complete" and e.get("turn")})
    out = []
    for item, n in turns:
        sel = {"item": item or None}
        pause = _first(trace, "vad_pause", n, **sel)
        eos = pause.get("vad_eos") if pause else None
        done = _first(trace, "turn_complete", n, **sel)
        commit = _first(trace, "commit_sent", n, **sel)
        created = _first(trace, "talker_response_created", n, after=commit["t"] if commit else None, **sel)
        rid = created.get("response_id") if created else None
        chunk = _first(trace, "talker_first_audio_chunk", n, response_id=rid, **sel) if rid else None
        audible = _first(trace, "talker_audible_playback", n, response_id=rid, **sel) if rid else None
        stt = _first(trace, "stt_result", n, **sel)
        verdict = _first(trace, "smart_turn_verdict", n, **sel)
        t = lambda e: e["t"] if e else None  # noqa: E731
        out.append({
            "item": item or None,
            "turn": n,
            "user": (stt or {}).get("text"),
            "how": (done or {}).get("how"),
            "smart_turn": (verdict or {}).get("outcome"),
            "end_of_speech_to_turn_end": _diff(eos, t(done)),
            "turn_end_to_commit": _diff(t(done), t(commit)),
            "commit_to_response": _diff(t(commit), t(created)),
            "response_to_first_chunk": _diff(t(created), t(chunk)),
            "first_chunk_to_audible": _diff(t(chunk), t(audible)),
            "end_of_speech_to_audible": _diff(eos, t(audible)),
            "stt_secs": (stt or {}).get("secs"),
        })
    return out


def brain_report(rec) -> list[dict]:
    """Each request to the thinking assistant: its turn, time, outcome and the wait to be spoken."""
    trace = _trace(rec)
    out = []
    for sent in (e for e in trace if e.get("stage") == "brain_sent"):
        n = sent.get("turn")
        done = _first(trace, "brain_done", n, after=sent["t"])
        note = (done or {}).get("note")
        injected = _first(trace, "note_injected", n, after=done["t"]) if done and note else None
        status = (done or {}).get("status")
        outcome = ("no answer" if done is None else "failed" if status not in (None, "completed")
                   else "finding" if note else "nothing")
        out.append({"turn": n, "outcome": outcome, "secs": (done or {}).get("secs"), "finding": note,
                    "finding_to_injection": _diff(done["t"], injected["t"]) if injected else None,
                    "decision": (done or {}).get("decision")})
    return out


# Numbers, times and identifiers (words with a digit, an underscore, or an inner hyphen/dot and a digit).
_FACT = re.compile(r"\b(?:\d[\d:.,]*\d|\d|[A-Za-z]+[_-][A-Za-z0-9_-]*\d[A-Za-z0-9_-]*|[A-Za-z]*\d[A-Za-z0-9_]*)\b")


def facts_vs_brief(rec) -> list[dict]:
    """The facts (numbers, identifiers) the agent said that neither the brief nor a finding holds."""
    held = (rec.get("brief") or "") + "\n" + "\n".join(f.get("text") or "" for f in rec.get("findings") or [])
    out = []
    for e in rec.get("transcript") or []:
        if e.get("role") != "assistant" or e.get("kind") == "note":
            continue
        for fact in dict.fromkeys(_FACT.findall(e.get("text") or "")):
            if fact not in held:
                out.append({"turn": e.get("turn"), "fact": fact, "text": e.get("text")})
    return out


# A second agent heard in speech (the call is one mind: Voice-Channel.md, S4).
# Only a second speaker reporting something: "the agent" is also often the subject
# of a call (a coding agent), as in "so the agent never notices" (window 3b).
_OTHER_AGENT = re.compile(r"\bthinking assistant\b|\b(the|my|our) (agent|assistant|colleague) (notes|noted|confirms|"
                          r"confirmed|points out|pointed out|says|said|finds|found|reports|suggests|mentions|thinks|"
                          r"checked|tells|told|explains|adds|added)\b", re.IGNORECASE)
_OPTION = re.compile(r"\boption [A-Z]\b", re.IGNORECASE)


def voice_breaks(rec) -> list[dict]:
    """Spoken lines that refer to an agent or assistant: breaks of the single voice."""
    return [{"turn": e.get("turn"), "text": e.get("text")} for e in rec.get("transcript") or []
            if e.get("role") == "assistant" and _OTHER_AGENT.search(e.get("text") or "")]


def guessed_options(rec) -> list[dict]:
    """Replies that name an option to user words that named none: a reframing the talker
    may have mapped to an option itself (window 3b: "optional" taken for option C)."""
    out, last_user = [], None
    for e in rec.get("transcript") or []:
        if e.get("role") == "user":
            last_user = e
        elif (e.get("kind") == "reply" and last_user and last_user.get("turn") == e.get("turn")
              and not re.match(r"\s*so:", e.get("text") or "", re.IGNORECASE)):  # a read-back is not a guess
            if _OPTION.search(e.get("text") or "") and not re.search(r"\boptions?\b", last_user.get("text") or "",
                                                                      re.IGNORECASE):
                out.append({"turn": e.get("turn"), "user": last_user.get("text"), "reply": e.get("text")})
    return out


# Words every brief has (the template's headings and the call's own vocabulary):
# not evidence that one item's facts leaked into another.
_BRIEF_WORDS = {
    "because", "before", "brief", "briefs", "decide", "decided", "decision", "decisions", "expected", "figures",
    "identifiers", "matters", "option", "options", "others", "plain", "question", "questions", "recommend",
    "recommendation", "recommended", "repositories", "session", "sessions", "should", "situation", "through",
    "whether", "without", "within", "would", "could", "about", "their", "there", "which", "after", "being",
    "between", "change", "choice", "nothing", "something", "waiting", "unknown", "answer", "answered",
}
_WORD = re.compile(r"[A-Za-z][A-Za-z'-]{4,}")


def _item_terms(brief: str) -> set[str]:
    """The facts (numbers, identifiers) and distinctive words of a brief: 6+ letters, not brief
    vocabulary, and either in its title or used at least twice (a word that appears once,
    such as "choose", is not evidence of a leak: the 4a rerun flagged ordinary words)."""
    text = brief or ""
    title = text.splitlines()[0].lower() if text else ""
    counts: dict[str, int] = {}
    for w in _WORD.findall(text):
        if len(w) >= 6:
            counts[w.lower()] = counts.get(w.lower(), 0) + 1
    words = {w for w, c in counts.items() if c >= 2 or w in title} - _BRIEF_WORDS
    return set(_FACT.findall(text)) | words


def items_report(rec) -> list[dict]:
    """Per item of an inbox call (Voice-Channel.md § The Inbox Voice Mode, the experiment):
    the seam (the previous item's end to this item's first audible word) and the
    cross-item leaks (a fact or distinctive word of another item's brief, said during
    this item and absent from its own brief). A heuristic list to check by hand."""
    items = rec.get("items") or []
    trace = _trace(rec)
    terms = {i["n"]: _item_terms(i.get("brief") or "") for i in items}
    out = []
    for k, info in enumerate(items):
        n = info["n"]
        first = next((e for e in trace if e.get("stage") == "talker_audible_playback" and e.get("item") == n), None)
        seam = None
        if k and first is not None and items[k - 1].get("ended_rel") is not None:
            seam = first.get("rel", 0.0) - items[k - 1]["ended_rel"]
        spoken = [e for e in rec.get("transcript") or [] if e.get("item") == n and e.get("role") == "assistant"]
        own = terms.get(n, set())
        leaks, seen = [], set()
        for e in spoken:
            text = e.get("text") or ""
            said = set(_FACT.findall(text)) | {w.lower() for w in _WORD.findall(text) if len(w) >= 6}
            for other in items:
                if other["n"] == n:
                    continue
                for fact in sorted((said & terms.get(other["n"], set())) - own):
                    if (fact, other["n"]) not in seen:
                        seen.add((fact, other["n"]))
                        leaks.append({"fact": fact, "from_item": other["n"], "turn": e.get("turn"), "text": text})
        out.append({"n": n, "title": info.get("title"), "end_reason": info.get("end_reason"),
                    "decisions": info.get("decisions") or [], "open": info.get("open") or [],
                    "duration": _diff(info.get("started_rel"), info.get("ended_rel")), "seam": seam, "leaks": leaks})
    return out


def _secs(v):
    return "—" if v is None else f"{v:.2f}"


def report(call_dir) -> str:
    call_dir = Path(call_dir)
    rec = json.loads((call_dir / "call.json").read_text())
    lines = [f"# Call {rec.get('call_id')}: {rec.get('talker')}, {rec.get('kind')}, ended {rec.get('ended')}", ""]

    lines += ["## Turns", ""]
    if not _trace(rec):
        lines += ["(no trace in this record: it predates call_record.py's trace)", ""]
    else:
        cols = ("end_of_speech_to_turn_end", "turn_end_to_commit", "commit_to_response", "response_to_first_chunk",
                "first_chunk_to_audible", "end_of_speech_to_audible", "stt_secs")
        lines.append("| turn | user | how | " + " | ".join(c.replace("_", " ") for c in cols) + " |")
        lines.append("|" + "---|" * (3 + len(cols)))
        for t in turn_breakdown(rec):
            turn = t["turn"] if t["item"] is None else f"{t['item']}.{t['turn']}"
            lines.append(f"| {turn} | {t['user'] or ''} | {t['how'] or ''} ({t['smart_turn'] or '-'}) | "
                         + " | ".join(_secs(t[c]) for c in cols) + " |")
        lines.append("")

    if rec.get("items"):
        lines += [f"## Items ({rec.get('arm')} arm, order {rec.get('order')})", ""]
        for row in items_report(rec):
            verdict = call_dir / f"verdict-{row['n']}.md"
            lines.append(f"- item {row['n']}, {row['title']}: {_secs(row['duration'])} s, ended {row['end_reason']}"
                         + (f"; seam {_secs(row['seam'])} s" if row["seam"] is not None else "")
                         + (f"; decided: {' '.join(row['decisions'])}" if row["decisions"] else "")
                         + (f"; open: {' '.join(row['open'])}" if row["open"] else "")
                         + (f"; {verdict.name}" if verdict.exists() else f"; {verdict.name}: none"))
            for leak in row["leaks"]:
                lines.append(f"  - {leak['fact']!r} leaked from item {leak['from_item']} (turn {leak['turn']}): "
                             f"\"{leak['text']}\"")
        lines.append("")
    for t in rec.get("timings") or []:
        # An opening's timing says whether it was made while the call rang (question 17, A).
        how = "" if "prepared" not in t else (" (prepared)" if t["prepared"] else " (live)")
        lines.append(f"- page timing: turn {t.get('turn')} {t.get('what')} {_secs(t.get('secs'))} s{how}")
    lines.append("")

    lines += ["## Playback", ""]
    audio = rec.get("audio") or {}
    player, chunks = audio.get("player"), audio.get("talker_chunks")
    if player:
        lines.append(f"- page player: underruns: {player.get('underruns')}, {_secs(player.get('underrun_secs'))} s "
                     f"silent; AudioContext {player.get('context_rate')} Hz, base latency "
                     f"{_secs(player.get('base_latency'))} s")
    if chunks:
        ratio = chunks.get("realtime_ratio")
        lines.append(f"- talker chunks: {chunks.get('count')}, late (over 100 ms): {chunks.get('gaps_over_100ms')}, "
                     f"latest {_secs(chunks.get('max_gap_secs'))} s; talker pace "
                     + (f"{ratio:.2f}x real time" if ratio is not None else "unknown")
                     + (" (below 1: it falls behind, and playback must wait)" if ratio is not None and ratio < 1
                        else ""))
        for r in chunks.get("responses") or []:
            pace = r.get("realtime_ratio")
            lines.append(f"  - turn {r.get('turn')} {r.get('kind')}: {r.get('chunks')} chunks, "
                         + (f"{pace:.2f}x" if pace is not None else "pace unknown")
                         + f", {r.get('late_chunks')} late (max {_secs(r.get('max_late_secs'))} s), "
                         f"{r.get('stalls')} stalls ({_secs(r.get('stall_secs'))} s)")
    server = audio.get("server_player")
    if server:
        lines.append(f"- server player stalls: {server.get('underruns')}, {_secs(server.get('underrun_secs'))} s "
                     "of silence mid-reply (the talker behind real time)")
    ws = audio.get("ws")
    if ws:
        rtt, jitter = ws.get("rtt_ms") or {}, ws.get("jitter_ms") or {}
        lines.append(f"- WebSocket: round trip median {rtt.get('median')} ms, p90 {rtt.get('p90')} ms, "
                     f"max {rtt.get('max')} ms; frame jitter p90 {jitter.get('p90')} ms, max {jitter.get('max')} ms "
                     "(against the 20 ms pace)")
    if player and player.get("lead_secs") is not None:
        lines.append(f"- page lead at the end: {_secs(player.get('lead_secs'))} s")
    if not audio:
        lines.append("(no playback counters in this record)")
    lines.append("")

    lines += ["## Thinking assistant", ""]
    brain = brain_report(rec)
    for b in brain:
        lines.append(f"- turn {b['turn']}: {b['outcome']} after {_secs(b['secs'])} s"
                     + (f"; spoken {_secs(b['finding_to_injection'])} s later: {b['finding']}" if b["finding"] else "")
                     + (f"; decision: {b['decision']}" if b["decision"] else ""))
    if not brain:
        lines.append("(not asked)" if _trace(rec) else "(no trace)")
    lines.append("")

    lines += ["## Facts against the brief", ""]
    if not rec.get("brief"):
        lines.append("(the record has no brief text: nothing to check against)")
    else:
        flagged = facts_vs_brief(rec)
        lines += [f"- turn {f['turn']}: {f['fact']!r} in \"{f['text']}\"" for f in flagged] or ["(none flagged)"]
    lines.append("")

    lines += ["## Single voice", ""]
    breaks = voice_breaks(rec)
    lines += [f"- turn {b['turn']}: \"{b['text']}\"" for b in breaks] or ["(no spoken line refers to an agent)"]
    guesses = guessed_options(rec)
    if guesses:
        lines.append("")
        lines.append("Replies that named an option the user did not (check the mapping):")
        lines += [f"- turn {g['turn']}: user \"{g['user']}\" -> \"{g['reply']}\"" for g in guesses]
    lines.append("")

    lines += ["## Hosts", ""]
    for s in rec.get("host_load") or []:
        shown = {k: v for k, v in s.items() if k not in ("t", "rel", "host", "error", "load5", "load15")}
        lines.append(f"- {_secs(s.get('rel'))} s {s.get('host')}: "
                     + ", ".join(f"{k} {v}" for k, v in shown.items())
                     + (f", error {s['error']}" if s.get("error") else ""))
    if not rec.get("host_load"):
        lines.append("(no host samples)")
    lines.append("")

    lines += ["## Verdict", ""]
    verdict = call_dir / "verdict.md"
    decisions = [d.get("text") or "" for d in rec.get("decisions") or []]
    items = rec.get("items") or []
    if items:
        # An inbox call: one verdict-<n>.md per item (window 4b read none of them).
        texts = []
        for item in items:
            path = call_dir / f"verdict-{item.get('n')}.md"
            lines += [f"### Item {item.get('n')}: {item.get('title') or ''}", ""]
            if path.exists():
                texts.append(path.read_text())
                lines.append(texts[-1].strip())
            else:
                lines.append(f"(no {path.name})")
            lines.append("")
        joined = "\n".join(texts)
        matched = [d for d in decisions if d and d.strip().rstrip(".") in joined]
        lines.append(f"- {len(matched)} of {len(decisions)} recorded decisions appear in the verdicts")
    elif verdict.exists():
        text = verdict.read_text()
        lines.append(text.strip())
        lines.append("")
        matched = [d for d in decisions if d and d.strip().rstrip(".") in text]
        lines.append(f"- {len(matched)} of {len(decisions)} recorded decisions appear in verdict.md"
                     + ("; the verdict matches a recorded decision" if matched else ""))
    else:
        lines.append("(no verdict.md in this record)")
        lines.append(f"- recorded decisions: {decisions or 'none'}")
    lines.append("")
    return "\n".join(lines)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("call_dir")
    ap.add_argument("--out", help="write the report here (default: stdout)")
    opts = ap.parse_args(argv)
    text = report(opts.call_dir)
    if opts.out:
        Path(opts.out).write_text(text)
    else:
        print(text)
    return 0


if __name__ == "__main__":
    sys.exit(main())
