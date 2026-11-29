#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-R3's scripted answer corpus: answers to pending read-backs, covering
every form of Voice-Read-Back.md § Answering a Read-Back, near misses and
ambiguous answers, each with its expected parse and the rounds to OK it
implies (milestones/2026-11-21-Voice-Use-Cases.milestones.org, VUC-R3,
vuc_r3_answer_pattern_accuracy).

    python3 r3_corpus.py --freeze    # say -o every answer, write corpus/manifest.json (once)
    python3 r3_corpus.py --check     # the corpus on disk against the manifest
    python3 r3_corpus.py --restore   # re-make missing WAVs, then --check

Each answer has: the read-back it answers (READBACKS), what `say` speaks,
the scripted text (the transcript a perfect STT would give), the expected
parse and the rounds to OK.

Pre-registered scoring (fixed before any run; r3_bench.py implements it):
- Parsed right: the parser's kind equals the expected kind, and
    replace: the target (the read-back text it replaces) is the expected one
             and the replacement equals it with case, spacing and
             punctuation ignored (answers.alnum_key);
    spell:   the target is the expected one and the spelled string is
             exactly the expected one;
    drop_item: the same item; reanchor_item: the same item and line, or the
             same `about` text (alnum_key);
    scratch: the same new text (alnum_key), or both none;
    confirm, cancel, ambiguous, no_match: the kind alone.
- Rounds to OK, implied (`rounds`, per answer): confirm 0; one correction
  (replace, spell, an item operation, scratch) 1; ambiguous 2 (asked about
  once, then answered); no_match 1 (the model fallback takes it as one
  correction round, Voice-Read-Back.md); cancel: none (no OK follows;
  cancel answers are left out of the rounds median, kept in the accuracy).
- Rounds to OK, measured from a parse: parsed right -> the implied rounds;
  parsed as ambiguous or no_match when a definite answer was expected ->
  implied + 1 (asked once, said again); parsed as another correction ->
  implied + 2 (one round to undo, one to redo); parsed as confirm or cancel
  when it was not -> failed (a wrong commit or lost input; counted as
  infinitely many rounds in the median).
- The threshold (approved 2026-11-22 by Zahary Karadjov): on the answers read
  through T1's STT, at least 90 % parsed right and a median of at most 1
  round to OK. Reported beside it, not replacing it: the same on the
  scripted text (the upper bound with perfect transcription).

The WAVs live in WAV_DIR (~/vuc-work.noindex/r3/wavs, VUC_R3_WAVS moves it),
made exactly as stt_prompt_bench.wav_for makes its audio
(../latency/corpus_manifest.py).

Standard library only.
"""

from __future__ import annotations

import argparse
import os
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent / "latency"))

import answers as A  # noqa: E402
import corpus_manifest as cm  # noqa: E402

SCHEMA = "voice-poc.vuc-r3.corpus.v1"
MANIFEST = HERE / "corpus" / "manifest.json"
WAV_DIR = Path(os.environ.get("VUC_R3_WAVS", Path.home() / "vuc-work.noindex/r3/wavs"))
WAV_DIR_NOTE = ("stt_prompt_bench keeps its WAVs under ~/.cache/agent-harbor/voice-poc/latency/; the VUC first wave "
                "writes only under ~/vuc-work.noindex/<track>/, so these are in ~/vuc-work.noindex/r3/wavs "
                "(VUC_R3_WAVS moves them). Same format as the bench's (say -o, LEI16@16000).")
# The confirm words this corpus was registered and measured with (b56ed27c442, VUC-R3).
# The spec has since replaced "send it" by "go ahead" (approved 2026-11-24, VUC-S14), and
# answers.py's default follows it; R3 re-scores with these words so its results stay on
# record as measured (VUC-R7).
CONFIRM_WORDS = ("ok", "yes", "correct", "send it")
ROUNDS = {"confirm": 0, "replace": 1, "spell": 1, "drop_item": 1, "reanchor_item": 1, "scratch": 1,
          "ambiguous": 2, "no_match": 1, "cancel": None}


def C(corrected, original, conf=0.9):
    return A.Correction(original, corrected, conf)


# The pending read-backs: (text, corrections, anchors, destination). Marked
# words are the corrections; the last marked word is the last in the text.
READBACKS = {
    "task": A.ReadBack(
        "task", "Add a BM25 fallback to the ACP bridge and store vectors in sqlite-vec.",
        (C("BM25", "bee and 25", 0.82), C("ACP bridge", "a seep bridge"), C("sqlite-vec", "sequel light vec", 0.71)),
        "A new task in agent-harbor: add a BM25 fallback.", (), "task"),
    "review3": A.ReadBack(
        "review3", "The retry loop in fetch_page never ends. Rename the helper to backoff_delay. Log the error first.",
        (C("fetch_page", "fetch page"), C("backoff_delay", "back off delay", 0.8)),
        "3 feedback items for session fix-fetch.",
        (A.Anchor(0, "src/fetch.rs:40"), A.Anchor(1, "src/fetch.rs:72"), A.Anchor(2, "src/fetch.rs:118")),
        "session_input"),
    "session": A.ReadBack(
        "session", "Raise MAX_REPLAY_BATCH to 512 and rerun test_ledger_replay_after_crash.",
        (C("MAX_REPLAY_BATCH", "max replay batch"), C("test_ledger_replay_after_crash", "test ledger replay after crash")),
        "Send to session fix-ledger-sync.", (), "session_input"),
    "call": A.ReadBack(
        "call", "Go with option B and keep LedgerWriter single-threaded.",
        (C("LedgerWriter", "ledger writer", 0.88),), "Decision for the ledger-sync call.", (), "call_decision"),
    "spec": A.ReadBack(
        "spec", "Add a section on end_silence_ms to Voice-Read-Back.md.",
        (C("end_silence_ms", "end silence ms"), C("Voice-Read-Back.md", "voice read back dot md")),
        "A spec draft for Voice-Read-Back.md.", (), "spec_draft"),
    "review2": A.ReadBack(
        "review2", "This test is flaky. Use waitForReadBack here instead.",
        (C("waitForReadBack", "wait for read back", 0.85),), "2 feedback items for session webui-e2e.",
        (A.Anchor(0, "webui/tests/voice-panel.spec.ts:31"), A.Anchor(1, "webui/tests/voice-panel.spec.ts:57")),
        "session_input"),
}


def rep(target, replacement):
    return {"kind": "replace", "target": target, "replacement": replacement}


def spell(target, spelled):
    return {"kind": "spell", "target": target, "spelled": spelled}


def k(kind, **kw):
    return {"kind": kind, **kw}


# (read-back, what say speaks, the scripted text or None for the same, expected parse)
ANSWERS = [
    # -- confirm (configured words, okay/OK variants, fillers) --
    ("task", "OK.", None, k("confirm")),
    ("task", "Okay.", None, k("confirm")),
    ("session", "Yes.", None, k("confirm")),
    ("call", "Correct.", None, k("confirm")),
    ("spec", "Send it.", None, k("confirm")),
    ("review3", "Yes, send it.", None, k("confirm")),
    ("review2", "OK, send it.", None, k("confirm")),
    ("call", "Yes please.", None, k("confirm")),
    ("session", "Correct, thanks.", None, k("confirm")),
    ("task", "Okay, thank you.", None, k("confirm")),
    ("spec", "Yes, correct.", None, k("confirm")),
    ("review3", "OK, send it please.", None, k("confirm")),
    # -- cancel --
    ("task", "Cancel.", None, k("cancel")),
    ("session", "Cancel that.", None, k("cancel")),
    ("call", "Never mind.", None, k("cancel")),
    ("spec", "Forget it.", None, k("cancel")),
    ("review3", "Abort.", None, k("cancel")),
    ("review2", "Cancel it.", None, k("cancel")),
    ("task", "No, cancel.", None, k("cancel")),
    ("session", "Cancel please.", None, k("cancel")),
    # -- replace: not X, Y --
    ("task", "Not ACP bridge, ACP adapter.", None, rep("ACP bridge", "ACP adapter")),
    ("task", "No, not BM25, FTS5.", None, rep("BM25", "FTS5")),
    ("task", "Not sqlite-vec, Qdrant.", "Not sqlite-vec, Qdrant.", rep("sqlite-vec", "Qdrant")),
    ("session", "Not 512, 256.", None, rep("512", "256")),
    ("session", "Not max replay batch, max replay bytes.", None, rep("MAX_REPLAY_BATCH", "max replay bytes")),
    ("call", "Not option B, option A.", None, rep("option B", "option A")),
    ("call", "Not single-threaded, multi-threaded.", None, rep("single-threaded", "multi-threaded")),
    ("spec", "Not end silence ms, end silence seconds.", None, rep("end_silence_ms", "end silence seconds")),
    ("review3", "Not backoff delay, retry delay.", None, rep("backoff_delay", "retry delay")),
    ("review3", "Not fetch page, fetch pages.", None, rep("fetch_page", "fetch pages")),
    ("review2", "Not flaky, failing.", None, rep("flaky", "failing")),
    ("review2", "No, not here, there.", None, rep("here", "there")),
    # -- replace: change X to Y (and replace X with Y) --
    ("task", "Change BM25 to FTS5.", None, rep("BM25", "FTS5")),
    ("task", "Change the ACP bridge to the ACP adapter.", None, rep("the ACP bridge", "the ACP adapter")),
    ("task", "Replace sqlite-vec with Qdrant.", None, rep("sqlite-vec", "Qdrant")),
    ("session", "Change 512 to 1024.", None, rep("512", "1024")),
    ("session", "Change raise to lower.", None, rep("Raise", "lower")),
    ("call", "Change option B to option A.", None, rep("option B", "option A")),
    ("call", "Change Ledger Writer to Ledger Reader.", None, rep("LedgerWriter", "Ledger Reader")),
    ("spec", "Change section to subsection.", None, rep("section", "subsection")),
    ("spec", "Change Voice Read Back dot md to Voice Channel dot md.", "Change Voice-Read-Back.md to Voice-Channel.md.",
     rep("Voice-Read-Back.md", "Voice-Channel.md")),
    ("review3", "Change the helper to the wrapper.", None, rep("the helper", "the wrapper")),
    ("review3", "Change first to last.", None, rep("first", "last")),
    ("review2", "Yes, but change flaky to slow.", None, rep("flaky", "slow")),
    # -- replace: it's Y (the last marked word) --
    ("task", "It's sqlite-vss.", None, rep("sqlite-vec", "sqlite-vss")),
    ("call", "It's LedgerReader.", None, rep("LedgerWriter", "LedgerReader")),
    ("session", "It's test ledger replay.", None, rep("test_ledger_replay_after_crash", "test ledger replay")),
    ("spec", "It's Voice Channel dot md.", "It's Voice-Channel.md.", rep("Voice-Read-Back.md", "Voice-Channel.md")),
    ("review3", "It's retry delay.", None, rep("backoff_delay", "retry delay")),
    ("review2", "It's waitForIdle.", None, rep("waitForReadBack", "waitForIdle")),
    ("review3", "No, it's backoff_ms.", None, rep("backoff_delay", "backoff_ms")),
    ("task", "It is pgvector.", None, rep("sqlite-vec", "pgvector")),
    # -- spell (the last marked word) --
    ("task", "Spell it: S, Q, L, I, T, E, dash, V, S, S.", "Spell it: S Q L I T E dash V S S.", spell("sqlite-vec", "SQLITE-VSS")),
    ("task", "Spell it: lower case, s, q, l, i, t, e, dash, v, s, s.", "Spell it: lower case s q l i t e dash v s s.",
     spell("sqlite-vec", "sqlite-vss")),
    ("call", "Spell it: L, W, two.", "Spell it: L W two.", spell("LedgerWriter", "LW2")),
    ("session", "Spell it: T, L, R, underscore, one.", "Spell it: T L R underscore one.",
     spell("test_ledger_replay_after_crash", "TLR_1")),
    ("spec", "Spell it: V, R, B, dot, M, D.", "Spell it: V R B dot M D.", spell("Voice-Read-Back.md", "VRB.MD")),
    ("review3", "Spell it: B, D, underscore, M, S.", "Spell it: B D underscore M S.", spell("backoff_delay", "BD_MS")),
    ("review2", "Spell it: W, F, R, B.", "Spell it: W F R B.", spell("waitForReadBack", "WFRB")),
    ("task", "Spell it: B, M, two, five.", "Spell it: B M two five.", spell("sqlite-vec", "BM25")),
    ("call", "It's spelled: L, D, G, R.", "It's spelled: L D G R.", spell("LedgerWriter", "LDGR")),
    ("session", "Spell it: A, B, C, dash, nine.", "Spell it: A B C dash nine.", spell("test_ledger_replay_after_crash", "ABC-9")),
    # -- item operations (feedback read-backs) --
    ("review3", "Drop the second one.", None, k("drop_item", item=1)),
    ("review3", "Drop the last one.", None, k("drop_item", item=2)),
    ("review3", "Remove the first one.", None, k("drop_item", item=0)),
    ("review3", "Delete item three.", None, k("drop_item", item=2)),
    ("review2", "Drop the first one.", None, k("drop_item", item=0)),
    ("review2", "Skip the second item.", None, k("drop_item", item=1)),
    ("review3", "The last one is about line 140.", None, k("reanchor_item", item=2, line=140, about=None)),
    ("review3", "The first one is about line 38.", None, k("reanchor_item", item=0, line=38, about=None)),
    ("review3", "The second one is about the backoff helper.", None,
     k("reanchor_item", item=1, line=None, about="the backoff helper")),
    ("review2", "The second one is about line 60.", None, k("reanchor_item", item=1, line=60, about=None)),
    ("review2", "The first one is on line 29.", None, k("reanchor_item", item=0, line=29, about=None)),
    ("review3", "Move the second one to line 75.", None, k("reanchor_item", item=1, line=75, about=None)),
    ("review3", "OK, but drop the last one.", None, k("drop_item", item=2)),
    # -- scratch that, then new text --
    ("task", "Scratch that. Add a test for the ACP bridge.", None, k("scratch", new_text="Add a test for the ACP bridge")),
    ("session", "Scratch that. Rerun the ledger tests only.", None, k("scratch", new_text="Rerun the ledger tests only")),
    ("call", "Scratch that. Go with option A.", None, k("scratch", new_text="Go with option A")),
    ("spec", "Scratch that.", None, k("scratch", new_text=None)),
    ("review3", "Scratch that. The retry loop is fine.", None, k("scratch", new_text="The retry loop is fine")),
    ("review2", "Scratch that.", None, k("scratch", new_text=None)),
    ("task", "Strike that. Add an FTS5 index.", None, k("scratch", new_text="Add an FTS5 index")),
    ("session", "Scratch that, raise it to 1024.", None, k("scratch", new_text="raise it to 1024")),
    # -- ambiguous (asked about once) --
    ("review3", "Drop that one.", None, k("ambiguous")),
    ("task", "It's fine.", None, k("ambiguous")),
    ("call", "It's correct.", None, k("ambiguous")),
    ("review2", "Drop this one.", None, k("ambiguous")),
    ("review3", "Change the to a.", None, k("ambiguous")),
    ("spec", "It's right.", None, k("ambiguous")),
    # -- no match (to the model fallback); near misses of each form --
    ("task", "Make it shorter.", None, k("no_match")),
    ("call", "Cancel the build.", None, k("no_match")),
    ("task", "OK, and add a test.", None, k("no_match")),
    ("session", "Yeah.", None, k("no_match")),
    ("review3", "Drop it.", None, k("no_match")),
    ("task", "Change it.", None, k("no_match")),
    ("spec", "Not now.", None, k("no_match")),
    ("session", "Spell it.", None, k("no_match")),
    ("task", "Drop the second one.", None, k("no_match")),
    ("review2", "Drop the fifth one.", None, k("no_match")),
    ("call", "Not option C, option D.", None, k("no_match")),
    ("spec", "Sounds good.", None, k("no_match")),
]


def items() -> list[dict]:
    out = []
    for n, (rb, spoken, text, expected) in enumerate(ANSWERS, 1):
        kind = expected["kind"]
        out.append({"id": f"r3a{n:03d}", "readback": rb, "voice": "Samantha" if n % 2 else "Daniel",
                    "spoken": spoken, "text": text or spoken, "expected": expected, "rounds": ROUNDS[kind]})
    return out


def readback_table() -> dict:
    """The pending read-backs, as the manifest records them."""
    return {name: {"corrected": rb.corrected, "understood": rb.understood, "destination": rb.destination,
                   "corrections": [{"original_text": c.original_text, "corrected_text": c.corrected_text,
                                    "confidence": c.confidence} for c in rb.corrections],
                   "anchors": [{"item": a.item, "ref": a.ref} for a in rb.anchors]}
            for name, rb in READBACKS.items()}


def structure_problems() -> list[str]:
    its = items()
    problems = []
    kinds = {i["expected"]["kind"] for i in its}
    missing = set(ROUNDS) - kinds
    if missing:
        problems.append(f"no answer of kind {sorted(missing)}")
    if not 90 <= len(its) <= 110:
        problems.append(f"{len(its)} answers, about 100 pre-registered")
    for i in its:
        if i["readback"] not in READBACKS:
            problems.append(f"{i['id']}: unknown read-back {i['readback']}")
    return problems


def manifest_problems(manifest: dict) -> list[str]:
    problems = structure_problems() + cm.text_problems(manifest, items(), SCHEMA)
    if manifest.get("readbacks") != readback_table():
        problems.append("the read-backs are not the manifest's")
    if manifest.get("confirm_words") != list(CONFIRM_WORDS):
        problems.append("the confirm words are not the manifest's")
    return problems


def freeze(wav_dir: Path = WAV_DIR, path: Path = MANIFEST) -> dict:
    problems = structure_problems()
    if problems:
        raise SystemExit("not frozen: " + "; ".join(problems))
    manifest = cm.build_manifest(SCHEMA, items(), wav_dir, WAV_DIR_NOTE, {
        "readbacks": readback_table(), "rounds_rule": {k: v for k, v in ROUNDS.items()},
        "confirm_words": list(CONFIRM_WORDS),
        "threshold": "on the answers read through T1's STT: >= 90 % parsed right and a median of <= 1 round to OK "
                     "(approved 2026-11-22 by Zahary Karadjov)"})
    cm.write_manifest(manifest, path)
    return manifest


def check(wav_dir: Path = WAV_DIR, path: Path = MANIFEST) -> list[str]:
    try:
        manifest = cm.load_manifest(path)
    except (OSError, ValueError) as e:
        return [f"cannot read the manifest {path}: {e}"]
    return manifest_problems(manifest) + cm.wav_problems(manifest, wav_dir)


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
        print(f"froze {m['count']} answers, corpus sha256 {m['corpus_sha256']}; wrote {args.manifest}")
        return 0
    if args.restore:
        cm.generate(items(), args.wav_dir)
    problems = check(args.wav_dir, args.manifest)
    for p in problems:
        print(f"FAIL: {p}")
    print("corpus OK" if not problems else f"{len(problems)} problem(s)")
    return 0 if not problems else 1


if __name__ == "__main__":
    sys.exit(main())
