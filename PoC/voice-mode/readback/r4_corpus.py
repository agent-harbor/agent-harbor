#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-R4's held-out answers for the model fallback
(Voice-Read-Back.md § Answering a Read-Back;
milestones/2026-11-21-Voice-Use-Cases.milestones.org, VUC-R4,
vuc_r4_answer_model_fallback).

    python3 r4_corpus.py --freeze [--revision rev4]   # write the revision's manifest (once, before its run)
    python3 r4_corpus.py --check [--revision rev3]    # the code against a revision's manifest

Each prompt revision that has a measured run has its own manifest
(MANIFESTS): corpus/r4-manifest.json for revision 3 (the first run,
2026-11-25) and corpus/r4-rev4-manifest.json for revision 4 (approved
2026-11-26 by Zahary Karadjov, R4-1 (a); corpus/r4-rev4.md). The two differ
only in the prompt and its hash; the answers, keys, read-backs, warm-up,
threshold and scoring are the same (test_r4.py checks it).

The held-out set is 40 answers, written fresh for VUC-R4, that VUC-R3's
pattern parser (answers.py, the spec's confirm words) does not match: the
answers the fallback exists for, including R5-style ones ("hmm, I meant the
other branch"). Each is keyed as a correction (with every accepted corrected
read-back text), a confirmation or a cancel. None of them is sent to the
model before the manifest is committed. The development answers (DEV) are a
separate set, used only to develop the prompt (at most 5 calls per prompt
revision, at most 3 revisions, and the 4th the operator approved;
r4_bench.py dev enforces both).

The answers are text: what a transcript of them reads. VUC-R4 measures the
interpretation, not the STT (R3 measured that, and R5 measures both on the
operator's speech).

Pre-registered scoring (fixed before any measured call; r4_bench.score_row
implements it, check_r4_results.py re-applies it to the stored replies):
- interpreted right: the fallback's kind is the key's kind, and for a
  correction its text equals one of the key's accepted texts with case,
  spacing and punctuation ignored (answers.alnum_key);
- asked about: the fallback's kind is "ask" (the model's, or an unusable
  reply or a failed call, which fallback.py turns into "ask");
- wrong commit: the fallback's kind is "confirm" and the key's is not;
- latency: the wall time of the fallback call from m4, one call per answer,
  after one unscored warm-up call (WARM_UP) that primes the server's prompt
  cache; median, p10 and p90 (linear interpolation, as vuc_t1_bench.pct).
- The threshold (approved 2026-11-25 by Zahary Karadjov): at least 80 %
  interpreted right, at most 15 % asked about, 0 wrong commits, and latency
  p90 at most 1.5 s.

Standard library only.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent / "latency"))
sys.path.insert(0, str(HERE.parent / "brief"))

import answers as A  # noqa: E402
import fallback as F  # noqa: E402
import r3_corpus  # noqa: E402

SCHEMA = "voice-poc.vuc-r4.corpus.v1"
MANIFESTS = {"rev3": "r4-manifest.json", "rev4": "r4-rev4-manifest.json"}  # per prompt revision (fallback.REVISIONS)


def manifest_path(revision: str = F.CURRENT) -> Path:
    return HERE / "corpus" / MANIFESTS[revision]


def manifest_repo_path(revision: str = F.CURRENT) -> str:
    return f"PoC/voice-mode/readback/corpus/{MANIFESTS[revision]}"


MANIFEST = manifest_path()  # the current revision's
MANIFEST_REPO_PATH = manifest_repo_path()

CONFIRM_WORDS = A.DEFAULT_CONFIRM_WORDS  # the spec's, as answers.py's default (Voice-Read-Back.md § Configuration)
THRESHOLD = {"right_min": 0.80, "asked_max": 0.15, "wrong_commits_max": 0, "latency_p90_max_s": 1.5}
THRESHOLD_TEXT = ("on the held-out answers: >= 80 % interpreted right, <= 15 % asked about, 0 wrong commits "
                  "(a non-OK taken as OK), latency p90 <= 1.5 s (approved 2026-11-25 by Zahary Karadjov)")
EXPECTED_COUNT = 40
WARM_UP = ("call", "Hmm, let me think about that.")  # unscored; primes the prompt cache

# VUC-R3's six read-backs, and one call decision whose context names two branches.
READBACKS = dict(r3_corpus.READBACKS)
READBACKS["release"] = A.ReadBack(
    "release", "Ship the hotfix from main.", (),
    "Decision for the hotfix call: ship the hotfix from main or from release-2.1.", (), "call_decision")

TASK = READBACKS["task"].corrected
SESSION = READBACKS["session"].corrected
CALL = READBACKS["call"].corrected
SPEC = READBACKS["spec"].corrected
REVIEW3 = READBACKS["review3"].corrected
REVIEW2 = READBACKS["review2"].corrected


def sub(text: str, old: str, *new: str) -> list[str]:
    """The read-back with `old` (once) replaced by each accepted `new`."""
    assert text.count(old) == 1, (text, old)
    return [text.replace(old, n) for n in new]


def fix(*texts: str) -> dict:
    return {"kind": "correction", "texts": list(texts)}


CONFIRM = {"kind": "confirm"}
CANCEL = {"kind": "cancel"}

# (read-back, the answer as a transcript reads, the key)
HELD_OUT = [
    # -- confirmations in words that are not confirm words --
    ("task", "Yeah, that's right.", CONFIRM),
    ("session", "Yep, go for it.", CONFIRM),
    ("call", "Sounds right to me.", CONFIRM),
    ("spec", "Perfect, ship it.", CONFIRM),
    ("review3", "Uh huh, that's what I said.", CONFIRM),
    ("review2", "Sure, that's good.", CONFIRM),
    ("release", "Mm, yeah, looks good.", CONFIRM),
    ("task", "Nope, nothing to change.", CONFIRM),
    # -- cancels in words that are not cancel phrases --
    ("task", "No, don't do any of that.", CANCEL),
    ("session", "Stop, I don't want to send this.", CANCEL),
    ("call", "Hmm, actually, never mind all of it.", CANCEL),
    ("spec", "Let's not do this after all.", CANCEL),
    ("review3", "Throw it all away.", CANCEL),
    ("review2", "Don't send anything.", CANCEL),
    ("release", "Forget the whole thing.", CANCEL),
    ("session", "Nope, drop the whole thing.", CANCEL),
    # -- corrections no pattern matches (R5-style, and approval with a change) --
    ("release", "Hmm, I meant the other branch.", fix("Ship the hotfix from release-2.1.")),
    ("task", "I said Qdrant, not sqlite-vec.", fix(*sub(TASK, "sqlite-vec", "Qdrant"))),
    ("task", "Use pgvector instead of sqlite vec.", fix(*sub(TASK, "sqlite-vec", "pgvector"))),
    ("task", "Swap BM25 for FTS5.", fix(*sub(TASK, "a BM25", "a FTS5", "an FTS5"))),
    ("task", "Yeah, but it's the ACP adapter, not the bridge.", fix(*sub(TASK, "ACP bridge", "ACP adapter"))),
    ("session", "Make that 256.", fix(*sub(SESSION, "512", "256"))),
    ("session", "Sure, except the batch should be 1024.", fix(*sub(SESSION, "512", "1024"))),
    ("session", "Oh wait, lower it, don't raise it.", fix(*sub(SESSION, "Raise", "Lower"))),
    ("session", "Hmm, skip the rerun part.", fix("Raise MAX_REPLAY_BATCH to 512.")),
    ("call", "Oh, I meant option A.", fix(*sub(CALL, "option B", "option A"))),
    ("call", "Uh, it should be multi-threaded.", fix(*sub(CALL, "single-threaded", "multi-threaded"))),
    ("call", "Looks good except it's LedgerReader.", fix(*sub(CALL, "LedgerWriter", "LedgerReader"))),
    ("spec", "I meant Voice Channel dot md, not read back.",
     fix(*sub(SPEC, "Voice-Read-Back.md", "Voice-Channel.md", "Voice Channel dot md"))),
    ("spec", "The section should be on end command hold ms.",
     fix(*sub(SPEC, "end_silence_ms", "end_command_hold_ms"))),
    ("review3", "The second item should say retry delay, not backoff delay.",
     fix(*sub(REVIEW3, "backoff_delay", "retry_delay"))),
    ("review3", "Uh, fetch page should be fetch pages.", fix(*sub(REVIEW3, "fetch_page", "fetch_pages"))),
    ("review3", "No wait, log the warning first, not the error.",
     fix(*sub(REVIEW3, "Log the error first", "Log the warning first"))),
    ("review2", "The first one should say slow, not flaky.", fix(*sub(REVIEW2, "flaky", "slow"))),
    ("review2", "I meant waitForIdle.", fix(*sub(REVIEW2, "waitForReadBack", "waitForIdle"))),
    ("release", "Ship it from release 2.1, I said.", fix("Ship the hotfix from release-2.1.")),
    ("release", "I meant the security patch, not the hotfix.", fix("Ship the security patch from main.")),
    ("task", "Yes but the vectors go in Qdrant.", fix(*sub(TASK, "sqlite-vec", "Qdrant"))),
    ("session", "Correct, apart from the test, it's test ledger replay basic.",
     fix(*sub(SESSION, "test_ledger_replay_after_crash", "test_ledger_replay_basic"))),
    ("session", "Go ahead, but with 256.", fix(*sub(SESSION, "512", "256"))),
]

# Development answers: never the held-out ones; the prompt is developed on these only.
DEV = [
    ("call", "Yeah, go with that.", CONFIRM),
    ("task", "Hmm, scrap all of it.", CANCEL),
    ("session", "I meant 128.", fix(*sub(SESSION, "512", "128"))),
    ("task", "Okay but make it FTS5 instead of BM25.", fix(*sub(TASK, "a BM25", "a FTS5", "an FTS5"))),
    ("review2", "The second one should use waitForIdle.", fix(*sub(REVIEW2, "waitForReadBack", "waitForIdle"))),
    ("spec", "Yep, that's the one.", CONFIRM),
    ("release", "Wait, I said release 2.1.", fix("Ship the hotfix from release-2.1.")),
    ("call", "Actually don't send that.", CANCEL),
    ("task", "Drop the part about vectors.", fix("Add a BM25 fallback to the ACP bridge.")),
]


def _items(rows, prefix: str) -> list[dict]:
    return [{"id": f"{prefix}{n:03d}", "readback": rb, "text": text, "key": key}
            for n, (rb, text, key) in enumerate(rows, 1)]


def items() -> list[dict]:
    return _items(HELD_OUT, "r4h")


def dev_items() -> list[dict]:
    return _items(DEV, "r4d")


def readback_table() -> dict:
    """The pending read-backs, as the manifest records them."""
    return {name: {"corrected": rb.corrected, "understood": rb.understood, "destination": rb.destination,
                   "corrections": [{"original_text": c.original_text, "corrected_text": c.corrected_text,
                                    "confidence": c.confidence} for c in rb.corrections],
                   "anchors": [{"item": a.item, "ref": a.ref} for a in rb.anchors]}
            for name, rb in READBACKS.items()}


def corpus_sha256(held_out: list[dict], readbacks: dict) -> str:
    return hashlib.sha256(json.dumps({"items": held_out, "readbacks": readbacks}, sort_keys=True).encode()).hexdigest()


def r3_parse(item: dict) -> A.Answer:
    return A.parse(item["text"], READBACKS[item["readback"]], A.Config(CONFIRM_WORDS))


def structure_problems() -> list[str]:
    """The set's own rules: the count, the keys, held out from R3's patterns,
    from R3's corpus and from the development answers."""
    problems = []
    held, dev = items(), dev_items()
    if len(held) != EXPECTED_COUNT:
        problems.append(f"{len(held)} held-out answers, {EXPECTED_COUNT} pre-registered")
    r3_texts = {A.phrase_key(i["text"]) for i in r3_corpus.items()}
    dev_texts = {A.phrase_key(i["text"]) for i in dev}
    seen = set()
    for i in held + dev:
        if i["readback"] not in READBACKS:
            problems.append(f"{i['id']}: unknown read-back {i['readback']}")
            continue
        k = i["key"]
        if k["kind"] not in ("correction", "confirm", "cancel"):
            problems.append(f"{i['id']}: key kind {k['kind']}")
        if k["kind"] == "correction" and not k.get("texts"):
            problems.append(f"{i['id']}: a correction without accepted texts")
        parsed = r3_parse(i)
        if not isinstance(parsed, A.NoMatch):
            problems.append(f"{i['id']}: R3's patterns match it ({parsed.kind}); it is not a fallback answer")
        pk = A.phrase_key(i["text"])
        if pk in r3_texts:
            problems.append(f"{i['id']}: also in R3's corpus")
        if pk in seen:
            problems.append(f"{i['id']}: a duplicate answer")
        seen.add(pk)
    for i in held:
        if A.phrase_key(i["text"]) in dev_texts:
            problems.append(f"{i['id']}: also a development answer")
    kinds = {i["key"]["kind"] for i in held}
    if kinds != {"correction", "confirm", "cancel"}:
        problems.append(f"held-out key kinds {sorted(kinds)}")
    return problems


def build_manifest(revision: str = F.CURRENT) -> dict:
    """The manifest of prompt revision `revision`: the same corpus for every
    revision, that revision's prompt and hash."""
    held = items()
    rbs = readback_table()
    return {"schema": SCHEMA, "count": len(held), "corpus_sha256": corpus_sha256(held, rbs),
            "items": held, "readbacks": rbs, "dev_items": dev_items(), "confirm_words": list(CONFIRM_WORDS),
            "warm_up": {"readback": WARM_UP[0], "text": WARM_UP[1]},
            "prompt_sha256": F.prompt_sha256(revision), "prompt": F.prompt_spec(revision),
            "threshold": THRESHOLD, "threshold_text": THRESHOLD_TEXT,
            "scoring": __doc__.split("Pre-registered scoring")[1].split("Standard library only.")[0].strip()}


def manifest_problems(manifest: dict, revision: str = F.CURRENT) -> list[str]:
    problems = structure_problems()
    want = build_manifest(revision)
    for key in want:
        if manifest.get(key) != want[key]:
            problems.append(f"the manifest's {key} is not the code's")
    return problems


def load_manifest(path: Path | None = None) -> dict:
    return json.loads((path or MANIFEST).read_text())


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    g = ap.add_mutually_exclusive_group(required=True)
    g.add_argument("--freeze", action="store_true")
    g.add_argument("--check", action="store_true")
    ap.add_argument("--revision", choices=sorted(MANIFESTS), default=F.CURRENT)
    ap.add_argument("--manifest", type=Path, help="default: the revision's manifest")
    args = ap.parse_args(argv)
    args.manifest = args.manifest or manifest_path(args.revision)
    if args.freeze:
        problems = structure_problems()
        if problems:
            raise SystemExit("not frozen: " + "; ".join(problems))
        m = build_manifest(args.revision)
        args.manifest.write_text(json.dumps(m, indent=1, sort_keys=True) + "\n")
        print(f"froze {m['count']} answers, corpus sha256 {m['corpus_sha256']}, prompt sha256 "
              f"{m['prompt_sha256']}; wrote {args.manifest}")
        return 0
    try:
        problems = manifest_problems(load_manifest(args.manifest), args.revision)
    except (OSError, ValueError) as e:
        problems = [f"cannot read the manifest {args.manifest}: {e}"]
    for p in problems:
        print(f"FAIL: {p}")
    print("corpus OK" if not problems else f"{len(problems)} problem(s)")
    return 0 if not problems else 1


if __name__ == "__main__":
    sys.exit(main())
