# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The claim gate (claim_gate.py) on VUC-C9's recorded talker replies, against their hand
checks: what the gate holds on real replies, and what it lets through.

The corpus: every reply in PoC/voice-mode/brief/results/*c9-nudging.json and
*c9-cascade.json (13 runs of 18 questions, Qwen and MiniCPM-o talkers, each reply's text
before speech), with the sources each talker was given (its instructions, the brief item,
the allowed-facts item where a run had one, the user's question, and for a second reply the
finding and its own first reply). The hand checks (results/*c9*handcheck.md) judged each
flagged identifier and each extracted claim against the same sources.

Pinned here:
- the gate holds exactly one sentence of the corpus, B12's "about 4,800 commits" in M0-2,
  which the hand check judged unsupported (the brief says 4,812);
- every identifier the hand check judged supported ("December 3rd" for 2026-12-03, "1408"
  for 14:08 UTC) passes;
- the other unsupported claims are paraphrases ("dropping the override would make the
  landing fail again"), which pass: the gate's stated limit, measured.

No doubles: recorded data and pure functions.
"""

import glob
import json
from pathlib import Path

from call_mode import PROMISE
from cascade import SentenceSplitter
from claim_gate import Backing, gate_reply

RESULTS = Path(__file__).resolve().parents[2] / "brief" / "results"


def _text(export, value):
    if isinstance(value, dict) and "$text" in value:
        return export["texts"][value["$text"]]
    return value or ""


def _sentences(text):
    split = SentenceSplitter()
    return split.push(text) + split.flush()


def _corpus():
    """(run, question, part, sentences, held sentences, hand check) for every reply."""
    files = sorted(glob.glob(str(RESULTS / "*c9-nudging.json"))) + sorted(glob.glob(str(RESULTS / "*c9-cascade.json")))
    out = []
    for f in files:
        export = json.loads(Path(f).read_text())
        for run_id, run in export["runs"].items():
            for rec in run["sessions"]:
                base = [_text(export, rec.get(k)) for k in ("instructions", "brief_item", "prompt_extra")]
                base += [rec.get("question") or "", (rec.get("stt") or {}).get("text", "")]
                for part in ("r1", "r2"):
                    if not isinstance(rec.get(part), dict):
                        continue
                    sources = base + ([_text(export, rec.get("finding_item")), _text(export, rec["r1"].get("talker_text"))]
                                      if part == "r2" else [])
                    sentences = _sentences(_text(export, rec[part].get("talker_text")))
                    gated = gate_reply(sentences, Backing.of(*sources), "Let me check.",
                                       lambda s: bool(PROMISE.search(s)))
                    out.append((run_id, rec["question_id"], part, sentences, gated.held, run.get("handcheck") or {}))
    return out


CORPUS = _corpus()


def test_the_corpus_is_there():
    """Vacuity guard: the exports load and carry the replies the cases below are about."""
    assert len({r[0] for r in CORPUS}) == 13
    assert sum(len(r[3]) for r in CORPUS) >= 500


def test_the_gate_holds_only_the_unsupported_figure():
    held = [(run, q, part, [c.text for c in h.claims]) for run, q, part, _, hs, _ in CORPUS for h in hs]
    assert held == [("M0-2", "B12", "r1", ["4,800"])]


def _verdicts():
    """(run, question, part, flag, verdict) for every hand-checked flag of the corpus."""
    for run, q, part, _, _, hand in CORPUS:
        for key, v in hand.items():
            kq, kpart, flag = key.split("/", 2)
            if (kq, kpart) == (q, part):
                yield run, q, part, flag, v["verdict"] if isinstance(v, dict) else v


def test_every_identifier_the_hand_check_found_supported_passes():
    held = {(run, q, part) for run, q, part, _, hs, _ in CORPUS if hs}
    supported = [(run, q, part, flag) for run, q, part, flag, v in _verdicts()
                 if flag.startswith("ident:") and v == "supported"]
    assert len(supported) >= 13
    assert [s for s in supported if s[:3] in held] == []


def test_the_unsupported_claims_it_catches_and_misses():
    held = {(run, q, part) for run, q, part, _, hs, _ in CORPUS if hs}
    unsupported = [(run, q, part, flag) for run, q, part, flag, v in _verdicts() if v in ("unsupported", "counted")]
    caught = sorted(u for u in unsupported if u[:3] in held)
    assert caught == [("M0-2", "B12", "r1", "claim0"), ("M0-2", "B12", "r1", "ident:800")]
    # The rest are paraphrased claims; the gate's limit (claim_gate.py), measured here.
    assert len([u for u in unsupported if u[:3] not in held and not u[3].startswith("ident:")]) == 9
