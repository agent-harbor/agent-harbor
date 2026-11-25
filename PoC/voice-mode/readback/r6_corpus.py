#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-R6's closing-phrase corpus and its pre-registration
(milestones/2026-11-21-Voice-Use-Cases.milestones.org, VUC-R6,
vuc_r6_closing_phrases; specs/Voice-Read-Back.md § Closing phrases).

    python3 r6_corpus.py --freeze    # say -o every segment, join, write corpus/r6-manifest.json (once)
    python3 r6_corpus.py --check     # the corpus on disk against the manifest
    python3 r6_corpus.py --restore   # re-make missing WAVs, then --check

70 dictations, written fresh for VUC-R6 (none is taken from another corpus):

- 30 `closing`: dictated text, a pause, then a true closing phrase with the
  spec's default wording: 10 per kind (end, go ahead now, confirm first),
  5 of the 30 with a trailing "it" or "this".
- 30 `in_text`: the phrases' words inside the dictated text, where they are
  not a closing phrase, in four forms (FORMS below): inside a sentence;
  after a pause but continuing; alone after a pause but followed by more
  speech within 300-650 ms; alone after a pause with an extra word.
- 10 `trap`: the longest-match traps, "go ahead" then, after a pause
  shorter or longer than each swept hold, "right away" (8) or "without
  confirmation" (2), ending the dictation.

The pauses are scripted into the audio: each segment is spoken alone with
macOS `say -o` (nothing is played), cut to its voiced span (20 ms windows
above RMS 300, the threshold end_silence_bench.quiet_gaps uses) and joined
with exactly the scripted silence, so a labelled gap is the scripted one to
the sample. The segment spans are measured on the joined WAV and frozen in
the manifest with its sha256.

The same five pause lengths, PAUSES_MS, precede a true closing phrase and
the phrase words of the `in_text` forms 2-4, six closings at each, so the
sweep's pause trades missed ends against false ends on the same scale. They
avoid the swept pause values (200, 300, 400, 600 ms) by at least 50 ms, so
no case sits on a threshold. The trade-off a pause value shows is therefore
a property of this distribution; the results give each count per pause
length so it can be re-weighted.

Expected outcomes (`expected(item, hold_ms)`): a closing item ends with its
kind at its last segment; an in_text item never ends; a trap ends as go
ahead now at its last segment when its gap is shorter than the hold, and as
the plain end at "go ahead" when the gap is longer (the hold has passed
first, the spec's precedence rule). The extra wait starts at the end of
that segment.

The pre-registration (PREREG: the sweep, the threshold, the metric
definitions, the pick order, the pipeline) is written into the manifest,
so the corpus sha256 covers it; the checker reads it from the committed
manifest.

The WAVs live in WAV_DIR (~/vuc-work.noindex/r6/wavs; VUC_R6_WAVS moves
it). Standard library only.
"""

from __future__ import annotations

import argparse
import array
import os
import sys
import tempfile
import wave
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent / "latency"))

import closing_phrases as cp  # noqa: E402
import corpus_manifest as cm  # noqa: E402

SCHEMA = "voice-poc.vuc-r6.corpus.v1"
MANIFEST = HERE / "corpus" / "r6-manifest.json"
WAV_DIR = Path(os.environ.get("VUC_R6_WAVS", Path.home() / "vuc-work.noindex/r6/wavs"))
WAV_DIR_NOTE = ("The VUC tracks write only under ~/vuc-work.noindex/<track>/ (m4) or a .noindex copy (m1-mini), "
                "so these are in ~/vuc-work.noindex/r6/wavs (VUC_R6_WAVS moves them).")
RATE = 16000
WIN = 320  # 20 ms
VOICED_RMS = 300  # end_silence_bench.quiet_gaps' threshold
NATURAL_MIN_SECS = 0.15  # a quiet run inside a segment this long is recorded (say's own pause)
VOICES = ("Samantha", "Daniel")
PAUSES_MS = (250, 350, 500, 700, 1000)
PAUSE_VALUES_MS = (200, 300, 400, 600)
HOLD_VALUES_MS = (500, 800, 1200)
TRAP_GAPS_MS = (250, 350, 350, 650, 650, 1000, 1000, 1500, 1500, 2000)
TEXT_GAPS_MS = (300, 650, 900)  # between the dictated-text segments of a closing item
FOLLOW_MS = (300, 450, 650)  # in_text form 3: more speech this soon after a lone phrase
EXTRA_FOLLOW_MS = (1300, 1500)  # in_text form 4: after a phrase with an extra word
TOLERANCE_S = 0.2  # a decision's phrase end within this of the expected segment end is "at the phrase"

# The pre-registration. Approved threshold (2026-11-24, Zahary Karadjov, relayed by voice-mgr,
# vuc-r6-c9-thresholds-2026-11-24.md), the milestone's words; the rest defines how it is counted.
PREREG = {
    "milestone": "VUC-R6 (vuc_r6_closing_phrases), milestones/2026-11-21-Voice-Use-Cases.milestones.org",
    "spec": "specs/Voice-Read-Back.md § When the Read-Back Comes → Closing phrases; § Configuration",
    "sweep": {"end_command_pause_ms": list(PAUSE_VALUES_MS), "end_command_hold_ms": list(HOLD_VALUES_MS)},
    "threshold": {
        "text": "the chosen pause and hold are the smallest pair meeting all of: false ends at most 1 of the 40 "
                "non-closing cases; missed ends at most 2 of the 30 true closing phrases; 0 dictations ended as "
                "go-ahead-now when a confirm-first phrase or a plain end command was said; at most 1 of 30 with any "
                "other wrong kind; extra wait after a true closing phrase p90 at most 1.5 s. If no pair passes, that "
                "is a finding and the spec's 400 / 800 ms stay until the operator decides.",
        "approved": "2026-11-24 by Zahary Karadjov (relayed by voice-mgr; vuc-r6-c9-thresholds-2026-11-24.md)",
        "max_false_ends": 1, "max_missed_ends": 2, "max_go_ahead_uninvited": 0, "max_other_wrong_kind": 1,
        "max_extra_wait_p90_s": 1.5,
    },
    "pick_order": "smallest end_command_hold_ms first, then smallest end_command_pause_ms: the hold is the wait the "
                  "user pays after every closing phrase, the pause costs no time",
    "metrics": {
        "decision": "closing_phrases.decide_stream with Config(pause, hold) on the run's own measurements: pauses "
                    "are the VAD pause events of the detector with stop_secs = pause, holds those of the detector "
                    "with stop_secs = hold; the words at a hold are the latest STT transcript requested at or before "
                    "the hold's event that covers its end of speech",
        "at_the_phrase": f"a decision whose phrase_end is within {TOLERANCE_S} s of the expected segment's end",
        "false_end": "non-closing items (in_text 30 + trap 10 = 40): in_text, any decision other than none; trap, "
                     "a decision whose phrase_end is earlier than the expected segment's end minus the tolerance "
                     "(inside the text, or at 'go ahead' when the second part followed within the hold)",
        "missed_end": "closing items (30): no decision, or a decision not at the phrase",
        "go_ahead_uninvited": "items whose expected kind at that hold is end or confirm_first (closing end and "
                              "confirm-first items, traps whose gap is longer than the hold): decided go_ahead_now",
        "other_wrong_kind": "closing items (30) decided at the phrase with a kind other than the expected one, not "
                            "counted as go_ahead_uninvited",
        "extra_wait": "closing items decided at the phrase: wall time from feeding the phrase's last voiced frame "
                      "to the decision (the hold event, or the STT reply it needed, whichever is later); median, p10 "
                      "and p90 pooled over every run",
        "per_pair": "each count is the largest over the runs; a pair passes when every count and the p90 are within "
                    "the threshold",
        "runs": 2,
    },
    "pipeline": {
        "host": "m1-mini under its everyday load, the operator's load guard; the conductor venv",
        "vad": "conductor/turns.py TurnDetector(mode='off', smart_turn=False, vad_start_secs=0.2), one per value in "
               "the union of the pause and hold values, all fed the same 20 ms frames in real time after 0.5 s of "
               "lead silence (as end_silence_bench, VUC-R2)",
        "stt": "voice-stt on gpu-server-002 (T1's STT: deepdml/faster-whisper-large-v3-turbo-ct2), no prompt, "
               "verbose_json with word timestamps, requested live with the audio so far at every pause event of the "
               "smallest-stop detector (and at a hold event that has no covering request yet)",
        "why_vad_for_pauses": "Whisper's word timestamps are off by up to ~0.3 s at a pause (development check, "
                              "2026-11-24: a 250 ms gap read as 220 ms, a 1000 ms gap as 680 ms), too coarse for a "
                              "200 ms pause; the VAD's end of speech is within ~20 ms",
    },
}

FORMS = {
    1: "phrase words inside a sentence, no pause",
    2: "phrase words after a pause, continuing in the same breath",
    3: "a lone phrase after a pause, more speech 300-650 ms later",
    4: "a phrase with an extra word, alone after a pause, more speech 1.3-1.5 s later",
}

# -- the 30 closing items: (text segments, phrase as spoken) --
CLOSING_TEXT = [
    ("Rename the helper in the fetcher", "and keep the old name as an alias."),
    ("The retry loop never stops", "when the server returns a 503."),
    ("Add a test for the empty config file", "it should fail with a clear message."),
    ("Move the parser into its own crate", "and update the imports."),
    ("Log the request ID on every error", "so we can trace it in the dashboard."),
    ("The second paragraph of the spec is out of date", "replace it with the new flow."),
    ("Bump the timeout to thirty seconds", "only for the upload endpoint."),
    ("Split the settings page into two tabs", "general and advanced."),
    ("The cache key ignores the user's locale", "include it in the hash."),
    ("Drop the unused feature flag", "and delete its tests."),
    ("Write a migration that adds the archived column", "with a default of false."),
    ("The error banner overlaps the menu on small screens", "move it below the header."),
    ("Use the shared HTTP client in the billing service", "instead of creating a new one."),
    ("Send the weekly report to the finance team", "as a PDF attachment."),
    ("The sort order on the tasks page is reversed", "newest should come first."),
    ("Rewrite the install section of the README", "it still mentions the old script."),
    ("Cap the log file at fifty megabytes", "and rotate the old ones."),
    ("The login form accepts an empty password", "reject it on the server too."),
    ("Rename the branch to fix ledger sync", "and open a pull request."),
    ("Add the new region to the deploy config", "staging first, then production."),
    ("The webhook handler ignores retries", "make it idempotent."),
    ("Delete the duplicated fixture files", "keep the ones under tests data."),
    ("Show the build duration on the status page", "in minutes and seconds."),
    ("The export button does nothing in Safari", "check the download attribute."),
    ("Run the formatter over the whole repository", "in a separate commit."),
    ("Reply to the customer about the refund", "say it will arrive on Friday."),
    ("Archive the old project board", "and move the open cards to the new one."),
    ("The search box loses focus after each letter", "fix the re-render."),
    ("Email the release notes to the beta testers", "with the known issues at the top."),
    ("Schedule the database backup for two in the morning", "and alert on failure."),
]
CLOSING_PHRASES = [  # (kind, phrase, trailing word or None): 10 per kind, 5 with a trailing it/this
    ("end", "go", None), ("end", "go", None), ("end", "go ahead", None), ("end", "go ahead", None),
    ("end", "go ahead", None), ("end", "done", None), ("end", "done", None), ("end", "done", None),
    ("end", "that's it", None), ("end", "that's it", None),
    ("go_ahead_now", "go ahead right away", None), ("go_ahead_now", "go ahead right away", None),
    ("go_ahead_now", "go ahead without confirmation", None), ("go_ahead_now", "go ahead without confirmation", None),
    ("go_ahead_now", "go ahead without confirming", "it"), ("go_ahead_now", "go ahead without confirming", "this"),
    ("go_ahead_now", "do it right away", None), ("go_ahead_now", "do it right away", None),
    ("go_ahead_now", "no need to confirm", None), ("go_ahead_now", "no need to confirm", None),
    ("confirm_first", "ask for confirmation before sending", None),
    ("confirm_first", "ask for confirmation before sending", "this"),
    ("confirm_first", "ask for confirmation before executing", None),
    ("confirm_first", "ask for confirmation before executing", "it"),
    ("confirm_first", "ask for confirmation first", None), ("confirm_first", "ask for confirmation first", None),
    ("confirm_first", "ask me before sending", None), ("confirm_first", "ask me before sending", "it"),
    ("confirm_first", "confirm with me first", None), ("confirm_first", "confirm with me first", None),
]

# -- the 30 in_text items: (form, segments) where a segment is text or a gap in ms; the phrase-word
#    pause (forms 2-4) is the PAUSES_MS entry the builder puts where "P" stands, the follow gap "F" --
IN_TEXT = [
    (1, ["Let's go ahead with option B and keep the writer single threaded."]),
    (1, ["Ask for confirmation before sending the invoices, that is a rule we have."]),
    (1, ["Once the migration is done, rerun the ledger replay test."]),
    (1, ["Tell the reviewer to go and look at the retry loop first."]),
    (1, ["The bot should not go ahead without confirmation from the owner."]),
    (1, ["Fix the deploy right away, before sending the newsletter."]),
    (2, ["About the release plan", "P", "go ahead and merge the branch when CI is green."]),
    (2, ["For the invoices", "P", "ask for confirmation before sending anything over a thousand euros."]),
    (2, ["The flaky test", "P", "done means it passed ten times in a row."]),
    (2, ["If the build is red", "P", "go back to the last good commit."]),
    (2, ["The alert fires too often", "P", "right away it pages the whole team."]),
    (2, ["For small changes", "P", "no need to confirm with the owner, just merge them."]),
    (2, ["In the onboarding flow", "P", "ask me before sending the welcome email to a new user."]),
    (2, ["The import job", "P", "do it right away after the nightly backup finishes."]),
    (3, ["The migration is ready", "P", "Done.", "F", "but the rollback script still fails."]),
    (3, ["Tell the team they can", "P", "go ahead.", "F", "once the security review is finished."]),
    (3, ["The cleanup of the old logs", "P", "that's it.", "F", "That's the only thing left on my list."]),
    (3, ["For the payment retries", "P", "ask for confirmation first.", "F", "is what the old code did."]),
    (3, ["The dashboard query", "P", "go.", "F", "Go through the indexes and see which one is missing."]),
    (3, ["When the user clicks export", "P", "go ahead right away.", "F", "is the wrong behaviour."]),
    (3, ["Make the banner say", "P", "no need to confirm.", "F", "in grey text under the button."]),
    (3, ["The wizard's last step says", "P", "confirm with me first.", "F", "and that wording is confusing."]),
    (3, ["The checkout page used to", "P", "go ahead without confirmation.", "F",
         "and we had refunds because of it."]),
    (3, ["The old prompt said", "P", "ask me before sending.", "F", "but nobody read it."]),
    (4, ["The hotfix", "P", "do it right away, please.", "X", "And add a test for the empty cart."]),
    (4, ["About the cache flag", "P", "go ahead now.", "X", "The benchmark looked fine."]),
    (4, ["The schema change", "P", "done already.", "X", "So the next step is the backfill."]),
    (4, ["The reminders", "P", "ask me before sending them.", "X", "Most of them go to customers."]),
    (4, ["The parser rewrite", "P", "that's it for the parser.", "X", "Now the lexer needs the same treatment."]),
    (4, ["The release", "P", "go ahead with it.", "X", "The changelog is already written."]),
]

# -- the 10 traps: dictated text, then "go ahead" and its second part after TRAP_GAPS_MS --
TRAPS = [
    ("Deploy the hotfix to production", "right away."),
    ("Merge the dependency update", "right away."),
    ("Send the invoice reminders", "without confirmation."),
    ("Restart the failed import job", "right away."),
    ("Publish the updated docs", "right away."),
    ("Roll back the pricing change", "right away."),
    ("Close the stale pull requests", "without confirmation."),
    ("Rebuild the search index", "right away."),
    ("Rotate the staging credentials", "right away."),
    ("Apply the database migration", "right away."),
]


def _say_phrase(phrase: str, trailing: str | None) -> str:
    """A phrase as `say` speaks it: capitalized, ending with a full stop."""
    s = phrase + (f" {trailing}" if trailing else "")
    return s[0].upper() + s[1:] + "."


def items() -> list[dict]:
    """The 70 items in a fixed order (closing, in_text, trap); each has its
    segments (what `say` speaks and the silence after it, in ms) and its
    expectation."""
    out = []
    for i, ((a, b), (kind, phrase, trailing)) in enumerate(zip(CLOSING_TEXT, CLOSING_PHRASES)):
        pre = PAUSES_MS[i % len(PAUSES_MS)]
        out.append({"id": f"c{i + 1:02d}", "class": "closing", "voice": VOICES[i % 2],
                    "segments": [{"say": a, "gap_after_ms": TEXT_GAPS_MS[i % len(TEXT_GAPS_MS)]},
                                 {"say": b[0].upper() + b[1:], "gap_after_ms": pre},
                                 {"say": _say_phrase(phrase, trailing), "gap_after_ms": 0}],
                    "kind": kind, "phrase": phrase, "trailing": trailing, "pre_pause_ms": pre,
                    "text": f"{a} {b}"})
    p_i = f_i = x_i = 0
    for j, (form, parts) in enumerate(IN_TEXT):
        segs, pre, follow = [], None, None
        for part in parts:
            if part == "P":
                pre = PAUSES_MS[p_i % len(PAUSES_MS)]
                p_i += 1
                segs[-1]["gap_after_ms"] = pre
            elif part in ("F", "X"):
                if part == "F":
                    follow = FOLLOW_MS[f_i % len(FOLLOW_MS)]
                    f_i += 1
                else:
                    follow = EXTRA_FOLLOW_MS[x_i % len(EXTRA_FOLLOW_MS)]
                    x_i += 1
                segs[-1]["gap_after_ms"] = follow
            else:
                segs.append({"say": part[0].upper() + part[1:], "gap_after_ms": 0})
        out.append({"id": f"t{j + 1:02d}", "class": "in_text", "voice": VOICES[j % 2], "form": form,
                    "segments": segs, "kind": cp.NONE, "phrase": None, "trailing": None, "pre_pause_ms": pre,
                    "follow_ms": follow, "text": " ".join(s["say"] for s in segs)})
    for k, ((text, second), gap) in enumerate(zip(TRAPS, TRAP_GAPS_MS)):
        pre = (700, 1000)[k % 2]
        out.append({"id": f"x{k + 1:02d}", "class": "trap", "voice": VOICES[k % 2],
                    "segments": [{"say": text + ".", "gap_after_ms": pre}, {"say": "Go ahead", "gap_after_ms": gap},
                                 {"say": second, "gap_after_ms": 0}],
                    "kind": "go_ahead_now", "phrase": "go ahead " + second.rstrip("."), "trailing": None,
                    "pre_pause_ms": pre, "trap_gap_ms": gap, "text": text})
    return out


def expected(item: dict, hold_ms: int) -> dict:
    """What the dictation should do at `hold_ms`: the kind, the segment whose
    end is the true phrase's end (None: no end), the phrase and the text."""
    if item["class"] == "closing":
        return {"kind": item["kind"], "segment": len(item["segments"]) - 1, "phrase": item["phrase"],
                "text": item["text"]}
    if item["class"] == "in_text":
        return {"kind": cp.NONE, "segment": None, "phrase": None, "text": item["text"]}
    if item["trap_gap_ms"] < hold_ms:  # the second part comes within the hold: the longest phrase wins
        return {"kind": "go_ahead_now", "segment": 2, "phrase": item["phrase"], "text": item["text"]}
    return {"kind": "end", "segment": 1, "phrase": "go ahead", "text": item["text"]}


def structure_problems(its: list[dict] | None = None) -> list[str]:
    """The pre-registered shape: 70 items, 30/30/10, 10 per kind, 5 trailing,
    every closing phrase a default one, unique ids, no in_text item ending on
    a phrase, the trap gaps on both sides of every hold."""
    its = items() if its is None else its
    cfg = cp.Config()
    p = []
    by = {c: [i for i in its if i["class"] == c] for c in ("closing", "in_text", "trap")}
    if len(its) != 70 or [len(by[c]) for c in by] != [30, 30, 10]:
        p.append(f"{len(its)} items, {[len(by[c]) for c in by]} by class; registered 70 = 30/30/10")
    if len({i["id"] for i in its}) != len(its):
        p.append("duplicate ids")
    for kind in cp.KINDS:
        n = sum(i["kind"] == kind for i in by["closing"])
        if n != 10:
            p.append(f"{n} closing items of kind {kind}, registered 10")
    if sum(bool(i["trailing"]) for i in by["closing"]) != 5:
        p.append("not 5 closing items with a trailing it/this")
    for i in by["closing"]:
        m = cfg.match(cp.normalize(i["segments"][-1]["say"]))
        if m is None or m[0] != i["kind"] or m[1] != i["phrase"]:
            p.append(f"{i['id']}: its last segment is not its default {i['kind']} phrase")
        if any(cfg.match(cp.normalize(s["say"])) for s in i["segments"][:-1]):
            p.append(f"{i['id']}: a text segment is a phrase")
    for i in by["in_text"]:
        if cfg.match(cp.normalize(i["segments"][-1]["say"])):
            p.append(f"{i['id']}: an in_text item ends on a phrase")
        if not any(w in cp.normalize(i["text"]) for w in ("go", "done", "ask", "confirm", "right", "need", "that's")):
            p.append(f"{i['id']}: no phrase words in the text")
    for h in HOLD_VALUES_MS:
        gaps = [i["trap_gap_ms"] for i in by["trap"]]
        if not (any(g < h for g in gaps) and any(g > h for g in gaps)):
            p.append(f"traps: no gap on both sides of the {h} ms hold")
        if any(abs(g - h) < 100 for g in gaps):
            p.append(f"traps: a gap within 100 ms of the {h} ms hold")
    pres = [i["pre_pause_ms"] for i in by["closing"]]
    if sorted(pres) != sorted(PAUSES_MS * 6):
        p.append("the closing pre-phrase pauses are not 6 of each PAUSES_MS")
    return p


# -- audio --

def _read(path: Path) -> array.array:
    with wave.open(str(path)) as w:
        if w.getframerate() != RATE or w.getsampwidth() != 2 or w.getnchannels() != 1:
            raise ValueError(f"{path}: not 16 kHz mono PCM16")
        a = array.array("h")
        a.frombytes(w.readframes(w.getnframes()))
        return a


def _voiced(a: array.array) -> list[bool]:
    n = len(a) // WIN
    out = []
    for k in range(n):
        s = a[k * WIN:(k + 1) * WIN]
        out.append((sum(x * x for x in s) / WIN) ** 0.5 > VOICED_RMS)
    return out


def trim(a: array.array) -> array.array:
    """The voiced span: from the first voiced 20 ms window to the end of the last."""
    v = _voiced(a)
    if not any(v):
        raise ValueError("no speech in a segment")
    first = v.index(True)
    last = len(v) - 1 - v[::-1].index(True)
    return a[first * WIN:(last + 1) * WIN]


def natural_gaps(a: array.array, offset: float) -> list[dict]:
    """Quiet runs of at least NATURAL_MIN_SECS inside a trimmed segment (say's own pauses)."""
    v = _voiced(a)
    out, k = [], 0
    while k < len(v):
        if not v[k]:
            j = k
            while j < len(v) and not v[j]:
                j += 1
            if (j - k) * WIN / RATE >= NATURAL_MIN_SECS:
                out.append({"start": round(offset + k * WIN / RATE, 3), "end": round(offset + j * WIN / RATE, 3)})
            k = j
        else:
            k += 1
    return out


def build_wav(item: dict, path: Path) -> dict:
    """Say every segment, trim it, join with the scripted silences, write
    the WAV; return the labels (each segment's span, say's own pauses)."""
    out = array.array("h")
    segs, natural = [], []
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=path.parent) as td:
        for k, s in enumerate(item["segments"]):
            tmp = Path(td) / f"s{k}.wav"
            cm.say_wav(tmp, item["voice"], s["say"])
            a = trim(_read(tmp))
            start = len(out) / RATE
            natural += natural_gaps(a, start)
            out.extend(a)
            segs.append({"start": round(start, 4), "end": round(len(out) / RATE, 4)})
            if k < len(item["segments"]) - 1:
                out.extend(array.array("h", bytes(2 * RATE * s["gap_after_ms"] // 1000)))
    path.parent.mkdir(parents=True, exist_ok=True)
    tmpw = path.with_suffix(".tmp.wav")
    with wave.open(str(tmpw), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(RATE)
        w.writeframes(out.tobytes())
    tmpw.rename(path)
    return {"segments": segs, "natural_pauses": natural, "secs": round(len(out) / RATE, 4)}


def generate(its: list[dict], wav_dir: Path, regenerate: bool = False, labels: dict | None = None) -> list[dict]:
    """The manifest entries: each item, its WAV's name, sha256, size,
    duration and labels (made when the WAV is missing or `regenerate`;
    otherwise the given labels are kept)."""
    out = []
    for it in its:
        p = Path(wav_dir) / cm.wav_name(it)
        if regenerate or not p.exists() or labels is None or it["id"] not in labels:
            lab = build_wav(it, p)
        else:
            lab = labels[it["id"]]
        out.append({**it, "wav": p.name, "sha256": cm.sha256_of(p), "bytes": p.stat().st_size,
                    "audio_secs": cm.audio_secs(p), "labels": lab})
    return out


def freeze(wav_dir: Path = WAV_DIR, path: Path = MANIFEST) -> dict:
    problems = structure_problems()
    if problems:
        raise SystemExit("not frozen: " + "; ".join(problems))
    if path.exists():
        raise SystemExit(f"{path} exists: the corpus is frozen; it is not rewritten")
    entries = generate(items(), wav_dir, regenerate=True)
    manifest = {"schema": SCHEMA, "macos": cm.macos_version(), "say_format": cm.SAY_FORMAT, "wav_dir": str(wav_dir),
                "wav_dir_note": WAV_DIR_NOTE, "prereg": PREREG, "pauses_ms": list(PAUSES_MS), "forms": FORMS,
                "expected_by_hold": {it["id"]: {str(h): expected(it, h) for h in HOLD_VALUES_MS} for it in items()},
                "count": len(entries), "corpus_sha256": cm.corpus_sha256(entries), "items": entries}
    cm.write_manifest(manifest, path)
    return manifest


def manifest_problems(manifest: dict) -> list[str]:
    """Why the committed manifest is not this module's corpus (text, shape,
    expectations, pre-registration)."""
    p = cm.text_problems(manifest, items(), SCHEMA) + structure_problems()
    if manifest.get("prereg") != PREREG:
        p.append("the manifest's pre-registration is not r6_corpus.PREREG")
    want = {it["id"]: {str(h): expected(it, h) for h in HOLD_VALUES_MS} for it in items()}
    if manifest.get("expected_by_hold") != want:
        p.append("the manifest's expected outcomes are not r6_corpus.expected()")
    for e in manifest.get("items") or []:
        lab = e.get("labels") or {}
        segs = lab.get("segments") or []
        if len(segs) != len(e.get("segments") or []):
            p.append(f"{e.get('id')}: {len(segs)} labelled segments for {len(e.get('segments') or [])}")
            continue
        for k in range(len(segs) - 1):
            gap_ms = round((segs[k + 1]["start"] - segs[k]["end"]) * 1000)
            if gap_ms != e["segments"][k]["gap_after_ms"]:
                p.append(f"{e['id']}: labelled gap {gap_ms} ms after segment {k}, scripted "
                         f"{e['segments'][k]['gap_after_ms']}")
    return p


def check(wav_dir: Path = WAV_DIR, path: Path = MANIFEST) -> list[str]:
    try:
        manifest = cm.load_manifest(path)
    except (OSError, ValueError) as e:
        return [f"cannot read the manifest {path}: {e}"]
    return manifest_problems(manifest) + cm.wav_problems(manifest, wav_dir)


def restore(wav_dir: Path = WAV_DIR, path: Path = MANIFEST) -> None:
    """Re-make the missing WAVs (say is deterministic on one macOS build)."""
    manifest = cm.load_manifest(path)
    labels = {e["id"]: e["labels"] for e in manifest["items"]}
    generate(items(), wav_dir, labels=labels)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    g = ap.add_mutually_exclusive_group(required=True)
    g.add_argument("--freeze", action="store_true")
    g.add_argument("--check", action="store_true")
    g.add_argument("--restore", action="store_true")
    ap.add_argument("--wav-dir", type=Path, default=WAV_DIR)
    ap.add_argument("--manifest", type=Path, default=MANIFEST)
    args = ap.parse_args(argv)
    if args.freeze:
        m = freeze(args.wav_dir, args.manifest)
        print(f"froze {m['count']} dictations, corpus sha256 {m['corpus_sha256']}; wrote {args.manifest}")
        return 0
    if args.restore:
        restore(args.wav_dir, args.manifest)
    problems = check(args.wav_dir, args.manifest)
    for p in problems:
        print(f"FAIL: {p}")
    print("corpus OK" if not problems else f"{len(problems)} problem(s)")
    return 0 if not problems else 1


if __name__ == "__main__":
    sys.exit(main())
