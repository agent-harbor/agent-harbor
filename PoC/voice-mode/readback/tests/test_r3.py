# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-R3's corpus (r3_corpus.py) and bench (r3_bench.py): the pre-registered
scoring rules, the text run, the dry run and the refusal while voice-stt is
down.

Doubles, and why they are justified:
- The manifest in the dry-run and refusal tests is built in memory from the
  real corpus with stand-in file hashes (corpus_or_exit is replaced),
  because those tests are about what the bench does after the corpus check;
  the committed manifest and the WAVs on disk are checked by their own tests.
- The refusal test points the bench at a local port nothing listens on: it
  shows the refusal without touching gpu-server-002, whose voice-stt is down.
- Parse results in the scoring tests are constructed directly, to reach
  each scoring rule (a wrong commit, a wrong correction) that the real
  parser may never produce on this corpus.
"""

import math
import socket

import answers as A
import corpus_manifest as cm
import pytest
import r3_bench as bench
import r3_corpus as corpus


def fake_manifest():
    entries = [{**i, "wav": cm.wav_name(i), "sha256": f"{n:064x}", "bytes": 1, "audio_secs": 1.0}
               for n, i in enumerate(corpus.items())]
    return {"schema": corpus.SCHEMA, "readbacks": corpus.readback_table(), "count": len(entries),
            "corpus_sha256": cm.corpus_sha256(entries), "items": entries}


def test_corpus_covers_every_form(testlog):
    assert corpus.structure_problems() == []
    kinds = {i["expected"]["kind"] for i in corpus.items()}
    testlog(sorted(kinds), len(corpus.items()))
    assert kinds == set(corpus.ROUNDS)


def test_committed_manifest_matches_the_code(testlog):
    m = cm.load_manifest(corpus.MANIFEST)
    found = corpus.manifest_problems(m)
    testlog(found)
    assert found == [] and m["count"] == len(corpus.items())


def test_committed_manifest_matches_the_wavs_on_this_host(testlog):
    if not corpus.WAV_DIR.is_dir():
        pytest.skip(f"no WAVs on this host ({corpus.WAV_DIR}); r3_corpus.py --restore makes them")
    assert cm.wav_problems(cm.load_manifest(corpus.MANIFEST), corpus.WAV_DIR) == []


def test_every_expected_target_is_in_its_read_back(testlog):
    for i in corpus.items():
        e = i["expected"]
        if e["kind"] in ("replace", "spell"):
            assert e["target"] in corpus.READBACKS[i["readback"]].corrected, i["id"]
        if e["kind"] in ("drop_item", "reanchor_item"):
            assert e["item"] < len(corpus.READBACKS[i["readback"]].anchors), i["id"]


@pytest.mark.parametrize("result,expected,right", [
    (A.Replace("BM25", 6, 10, "fts 5", "not"), {"kind": "replace", "target": "BM25", "replacement": "FTS5"}, True),
    (A.Replace("BM25", 6, 10, "FTS6", "not"), {"kind": "replace", "target": "BM25", "replacement": "FTS5"}, False),
    (A.Replace("ACP", 0, 3, "FTS5", "not"), {"kind": "replace", "target": "BM25", "replacement": "FTS5"}, False),
    (A.Spell("x", 0, 1, "BM25"), {"kind": "spell", "target": "x", "spelled": "BM25"}, True),
    (A.Spell("x", 0, 1, "bm25"), {"kind": "spell", "target": "x", "spelled": "BM25"}, False),
    (A.DropItem(1), {"kind": "drop_item", "item": 1}, True),
    (A.DropItem(2), {"kind": "drop_item", "item": 1}, False),
    (A.ReanchorItem(2, 140, None), {"kind": "reanchor_item", "item": 2, "line": 140, "about": None}, True),
    (A.ReanchorItem(2, 14, None), {"kind": "reanchor_item", "item": 2, "line": 140, "about": None}, False),
    (A.Scratch("Go with option A"), {"kind": "scratch", "new_text": "go with option a."}, True),
    (A.Scratch(None), {"kind": "scratch", "new_text": "x"}, False),
    (A.Ambiguous("its", "r"), {"kind": "ambiguous"}, True),
    (A.NoMatch("r"), {"kind": "confirm"}, False),
])
def test_parsed_right(result, expected, right, testlog):
    assert bench.parsed_right(result, expected) is right


def test_measured_rounds_rules(testlog):
    rep = {"kind": "replace", "target": "a", "replacement": "b"}
    assert bench.measured_rounds(A.Confirm(), {"kind": "confirm"}, 0, True) == 0
    assert bench.measured_rounds(A.Replace("a", 0, 1, "b", "not"), rep, 1, True) == 1
    assert bench.measured_rounds(A.NoMatch("x"), rep, 1, False) == 2
    assert bench.measured_rounds(A.Ambiguous("replace", "x"), rep, 1, False) == 2
    assert bench.measured_rounds(A.DropItem(0), rep, 1, False) == 3
    assert bench.measured_rounds(A.Confirm(), rep, 1, False) == math.inf
    assert bench.measured_rounds(A.Cancel(), rep, 1, False) == math.inf
    assert bench.measured_rounds(A.Confirm(), {"kind": "cancel"}, None, False) is None


def test_summary_threshold(testlog):
    def row(right, rounds, kind="replace"):
        return {"right": right, "rounds": rounds, "expected": {"kind": kind}}
    rows = [row(True, 1)] * 9 + [row(False, 2)]
    s = bench.summarize(rows)
    assert s["share_right"] == 0.9 and s["rounds"]["median"] == 1 and s["meets_threshold"]
    s = bench.summarize([row(True, 1)] * 8 + [row(False, 2)] * 2)
    assert not s["meets_threshold"]
    s = bench.summarize([row(True, 1)] * 4 + [row(False, "failed")] * 5 + [row(True, None, "cancel")])
    testlog(s)
    assert s["rounds"]["median"] == "failed" and s["rounds"]["failed"] == 5 and s["rounds"]["n"] == 9
    assert not s["meets_threshold"]


def test_text_run_is_the_upper_bound(testlog):
    rows = bench.text_rows()
    s = bench.summarize(rows)
    testlog(s)
    for r in rows:
        if not r["right"]:
            testlog("misparsed", r["id"], r["text"], r["expected"], r["parsed"])
    assert s["answers"] == len(corpus.items())
    export = bench.build_export(rows, "text", {"host": "test"}, fake_manifest())
    md = bench.markdown(export, "t")
    assert "not the threshold's run" in md and "## Misparsed" in md


def test_answer_prompt_is_the_read_back_plus_marked_words(testlog):
    p = bench.answer_prompt(corpus.READBACKS["call"])
    assert p == "Go with option B and keep LedgerWriter single-threaded. LedgerWriter"


def test_dry_run_opens_no_connection(monkeypatch, capsys, testlog):
    monkeypatch.setattr(socket, "create_connection", lambda *a, **k: pytest.fail("a connection was attempted"))
    monkeypatch.setattr(bench, "corpus_or_exit", lambda w, m: fake_manifest())
    assert bench.main(["--dry-run"]) == 0
    assert "no connection was opened" in capsys.readouterr().out


def test_spoken_run_refuses_while_voice_stt_is_unreachable(tmp_path, monkeypatch, capsys, testlog):
    monkeypatch.setattr(bench, "corpus_or_exit", lambda w, m: fake_manifest())
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    rc = bench.main(["--stt-url", f"http://127.0.0.1:{port}", "--export", str(tmp_path / "out")])
    err = capsys.readouterr().err
    testlog(rc, err)
    assert rc == bench.UNREACHABLE_EXIT and "REFUSED" in err and "starts no service" in err
    assert not (tmp_path / "out.json").exists()
