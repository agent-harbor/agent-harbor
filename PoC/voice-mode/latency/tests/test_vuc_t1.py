# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-T1: the corpus (vuc_t1_corpus.py), its manifest machinery
(corpus_manifest.py), the bench driver up to the STT call (vuc_t1_bench.py)
and the checker of its future export (check_vuc_t1_results.py).

Doubles, and why they are justified:
- The exports are synthetic, built by the real vuc_t1_bench.build_export and
  markdown from records whose transcripts and loads the test chooses. A real
  export needs voice-stt on gpu-server-002, which is down pending the
  operator's decision; and only chosen transcripts can show that the checker
  rejects an edited transcript or a moved pass mark.
- The manifest in the checker tests is built in memory from the real corpus
  (vuc_t1_corpus.items) with stand-in file hashes, because the checker reads
  only the manifest's texts and hashes, never the WAVs. The committed manifest
  and the WAVs on disk are checked separately (test_committed_manifest_*).
- The WAV-hash tests use small files the test writes, not `say` output, so
  they run without macOS speech and in milliseconds.
- The refusal test points the bench at a local port nothing listens on: it
  shows the bench refuses before any transcription and opens no other
  connection, without touching gpu-server-002.
- Bootstrap draws are reduced (DRAWS) for speed; the same number is passed to
  build_export and to the checker's recomputation, as a real run passes
  stt_prompt_bench.BOOTSTRAP to both.
"""

import copy
import json
import socket

import check_vuc_t1_results as checker
import corpus_manifest as cm
import guard
import pytest
import stt_prompt_bench as proto
import vuc_t1_bench as bench
import vuc_t1_corpus as corpus
from testlog import testlog  # noqa: F401 - the per-test log file (autouse fixture)

NAME = "2026-11-22-test-vuc-t1"
README = f"see [the run](results/{NAME}.md)"
DRAWS = 200


def host(load):
    return {"host": "m4", "at": 1.0, "loadavg": [load, load, load], "ncpu": 16, "memory_pressure": "normal",
            "memory_free_pct": 80}


def server(load, gpu=0):
    return {"host": "gpu-server-002.home.arpa", "at": 1.0, "loadavg": [load, load, load], "ncpu": 24,
            "gpus": [{"index": 0, "util_pct": 0, "mem_used_mib": 1, "mem_total_mib": 2},
                     {"index": 1, "util_pct": gpu, "mem_used_mib": 1, "mem_total_mib": 2}], "compute_apps": 2}


def fake_manifest():
    entries = [{**i, "wav": cm.wav_name(i), "sha256": f"{n:064x}", "bytes": 1, "audio_secs": 1.0}
               for n, i in enumerate(corpus.items())]
    return {"schema": corpus.SCHEMA, "contexts": corpus.context_table(), "count": len(entries),
            "corpus_sha256": cm.corpus_sha256(entries), "items": entries}


def default_hyp(u, c):
    return u["ref"] if c == "own" else u["spoken"]


def make(repeat=3, m4_load=2.0, hyp=default_hyp):
    """A synthetic export and its markdown; hyp(utterance, condition) -> transcript."""
    records = bench.new_records()
    for (uid, c), rec in records.items():
        u = next(x for x in bench.utterances() if x["id"] == uid)
        rec["audio_secs"] = 2.0
        rec["requests"] = [{"round": r, "secs": 0.25 + 0.001 * r, "text": hyp(u, c), "m4_load1": m4_load}
                           for r in range(1, repeat + 1)]
    recs = bench.finish_records(list(records.values()))
    rounds = [{"round": r, "load_before": host(m4_load), "server_before": server(2.0),
               "load_after": host(m4_load), "server_after": server(2.0), "started": 1.0, "finished": 2.0}
              for r in range(1, repeat + 1)]
    meta = {"host": "m4", "started": 1.0, "finished": 2.0, "stt_url": bench.STT_URL, "stt_model": bench.STT_MODEL,
            "repeat": repeat, "argv": []}
    export = bench.build_export(recs, rounds, meta, fake_manifest(), draws=DRAWS)
    export = json.loads(json.dumps(export))  # as read back from the file: nothing shared with the module
    return export, bench.markdown(export, NAME)


def problems(export, md, readme=README, manifest=None):
    return checker.check(export, md, readme, NAME, manifest or fake_manifest(), draws=DRAWS)


# --------------------------------------------------------------------------
# the corpus
# --------------------------------------------------------------------------


def test_corpus_shape_is_the_pre_registered_one(testlog):
    assert corpus.structure_problems() == []
    counts = {c: len(bench.utterances(c)) for c in corpus.CONTEXTS}
    testlog("per context", counts)
    assert counts == {"call-brief": 40, "review-page": 40, "dictation": 40}


def test_review_page_is_the_prototypes_corpus_and_prompt(testlog):
    rp = bench.utterances("review-page")
    assert [(u["id"], u["voice"], u["spoken"], u["ref"]) for u in rp] == \
        [(u["id"], u["voice"], u["spoken"], u["ref"]) for u in proto.utterances()]
    for u, p in zip(rp, proto.utterances()):
        assert bench.prompt_for("review-page", u["group"], "own") == proto.prompt_for(p["screen"], "screen")


def test_review_page_texts_match_the_prototypes_export(testlog):
    """The F8 export (results/2026-11-03-m4-stt-prompt.json) has the same texts and voices."""
    export = json.loads((bench.HERE / "results/2026-11-03-m4-stt-prompt.json").read_text())
    recorded = {r["id"]: (r["voice"], r["spoken"], r["ref"]) for r in export["records"]}
    for u in bench.utterances("review-page"):
        assert recorded[u["id"]] == (u["voice"], u["spoken"], u["ref"]), u["id"]
    testlog("matched", len(recorded))


def test_prompts_none_own_other(testlog):
    assert bench.prompt_for("call-brief", 0, "none") is None
    assert bench.prompt_for("call-brief", 0, "own") == corpus.material_prompt(corpus.CALL_BRIEFS[0]["material"])
    # other: the next context (call-brief -> review-page -> dictation -> call-brief), group + OTHER_SHIFT
    assert bench.prompt_for("call-brief", 1, "other") == proto.screen_prompt(proto.SCREENS[6])
    assert bench.prompt_for("review-page", 7, "other") == corpus.material_prompt(corpus.DICTATION[2]["material"])
    assert bench.prompt_for("dictation", 9, "other") == corpus.material_prompt(corpus.CALL_BRIEFS[4]["material"])
    with pytest.raises(ValueError):
        bench.prompt_for("dictation", 0, "screen")


def test_expected_identifiers_follow_the_bench_definition(testlog):
    assert corpus.expected_identifiers("Rerun test_ledger_replay_after_crash first.") == \
        ["test_ledger_replay_after_crash"]
    assert corpus.expected_identifiers("Is reprobuild still on dev?") == []
    for u in bench.utterances():
        assert [t.lower() for t in u["expected_identifiers"]] == proto.ref_identifiers(u["ref"])


def test_committed_manifest_matches_the_code(testlog):
    manifest = cm.load_manifest(corpus.MANIFEST)
    assert corpus.manifest_problems(manifest) == []
    assert manifest["count"] == 120


def test_committed_manifest_matches_the_wavs_on_this_host(testlog):
    if not corpus.WAV_DIR.is_dir():
        pytest.skip(f"no WAVs on this host ({corpus.WAV_DIR}); vuc_t1_corpus.py --restore makes them")
    found = cm.wav_problems(cm.load_manifest(corpus.MANIFEST), corpus.WAV_DIR)
    testlog("problems", found)
    assert found == []


def test_manifest_detects_edits(tmp_path, testlog):
    items = [{"id": "a", "voice": "Samantha", "spoken": "x"}, {"id": "b", "voice": "Daniel", "spoken": "y"}]
    for it in items:
        (tmp_path / cm.wav_name(it)).write_bytes(it["id"].encode())
    entries = [{**it, "wav": cm.wav_name(it), "sha256": cm.sha256_of(tmp_path / cm.wav_name(it))} for it in items]
    m = {"schema": "s", "count": 2, "corpus_sha256": cm.corpus_sha256(entries), "items": entries}
    assert cm.text_problems(m, items, "s") == [] and cm.wav_problems(m, tmp_path) == []
    edited = [dict(items[0], spoken="z"), items[1]]
    assert any("spoken" in p for p in cm.text_problems(m, edited, "s"))
    m2 = copy.deepcopy(m)
    m2["items"][1]["spoken"] = "q"
    assert any("corpus_sha256" in p for p in cm.text_problems(m2, [items[0], dict(items[1], spoken="q")], "s"))
    (tmp_path / "a-Samantha.wav").write_bytes(b"changed")
    (tmp_path / "b-Daniel.wav").unlink()
    found = cm.wav_problems(m, tmp_path)
    testlog(found)
    assert len(found) == 2 and "sha256" in found[0] and "missing" in found[1]


def test_manifest_is_written_once(tmp_path, testlog):
    p = tmp_path / "m.json"
    cm.write_manifest({"x": 1}, p)
    with pytest.raises(FileExistsError):
        cm.write_manifest({"x": 2}, p)
    assert json.loads(p.read_text()) == {"x": 1}


# --------------------------------------------------------------------------
# the driver: dry run and refusal
# --------------------------------------------------------------------------


def no_connections(monkeypatch):
    def refuse(*a, **k):
        raise AssertionError("a connection was attempted")
    monkeypatch.setattr(socket, "create_connection", refuse)


def test_dry_run_checks_the_corpus_and_opens_no_connection(monkeypatch, capsys, testlog):
    no_connections(monkeypatch)
    monkeypatch.setattr(bench, "corpus_or_exit", lambda w, m: fake_manifest())
    assert bench.main(["--dry-run"]) == 0
    out = capsys.readouterr().out
    testlog(out)
    assert "corpus OK (120 utterances" in out and "1080 requests" in out and "No connection" in out


def test_dry_run_refuses_a_corpus_that_does_not_match(tmp_path, monkeypatch, testlog):
    no_connections(monkeypatch)
    m = fake_manifest()
    m["items"][0]["ref"] = "edited"
    p = tmp_path / "manifest.json"
    p.write_text(json.dumps(m))
    with pytest.raises(SystemExit) as e:
        bench.main(["--dry-run", "--manifest", str(p), "--wav-dir", str(tmp_path)])
    testlog(e.value)
    assert "does not match" in str(e.value)


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


def test_run_refuses_while_voice_stt_is_unreachable(tmp_path, monkeypatch, capsys, testlog):
    monkeypatch.setattr(bench, "corpus_or_exit", lambda w, m: fake_manifest())
    monkeypatch.setattr(bench.proto, "BENCH_LOCK", tmp_path / "bench.lock")
    started = []
    monkeypatch.setattr(bench.guard, "server_load", lambda *a, **k: started.append("ssh") or {})
    stem = tmp_path / "out"
    rc = bench.main(["--stt-url", f"http://127.0.0.1:{free_port()}", "--export", str(stem)])
    err = capsys.readouterr().err
    testlog(rc, err)
    assert rc == bench.UNREACHABLE_EXIT
    assert "REFUSED" in err and "unreachable" in err and "starts no service" in err
    assert not (tmp_path / "out.json").exists() and started == []


def test_a_run_needs_an_export_stem(monkeypatch, testlog):
    monkeypatch.setattr(bench, "corpus_or_exit", lambda w, m: fake_manifest())
    with pytest.raises(SystemExit):
        bench.main([])


# --------------------------------------------------------------------------
# results and the checker
# --------------------------------------------------------------------------


def test_f8_verdict_bounds(testlog):
    def verdict(wer, rec):
        return bench.f8_verdict({"review-page": {"conditions": {"own": {"wer_exact": wer, "identifier_recall": rec}}}})
    assert verdict(0.49, 0.27)["passes"]
    assert verdict(0.44, 0.32)["passes"] and verdict(0.54, 0.22)["passes"]
    assert not verdict(0.5401, 0.27)["passes"] and not verdict(0.4399, 0.27)["passes"]
    assert not verdict(0.49, 0.2199)["passes"] and not verdict(0.49, None)["passes"]


def test_percentiles(testlog):
    assert bench.pct([1.0], 0.1) == 1.0
    assert bench.pct([0.0, 10.0], 0.9) == pytest.approx(9.0)
    assert bench.pct(list(range(11)), 0.1) == pytest.approx(1.0)


def test_valid_export_passes_the_checker_and_f8_is_its_own_verdict(testlog):
    export, md = make()
    found = problems(export, md)
    testlog("problems", found, "f8", export["summary"]["f8"])
    assert found == []
    # own transcripts equal the references: WER 0, so F8 (0.49 +- 0.05) is NOT reproduced
    assert export["summary"]["f8"]["passes"] is False and "**FAIL**" in md
    assert export["latency"]["status"] == "measured"
    assert set(export["latency"]["contexts"]["dictation"]["own"]) == {"n", "median", "p10", "p90"}


def test_an_export_reproducing_f8_passes(testlog):
    """Review-page transcripts chosen to land inside F8: the prototypes' own round-1
    `screen` transcripts (WER 0.486, recall 0.268)."""
    proto_export = json.loads((bench.HERE / "results/2026-11-03-m4-stt-prompt.json").read_text())
    screen = {r["id"]: r["transcript"] for r in proto_export["records"] if r["condition"] == "screen"}
    export, md = make(hyp=lambda u, c: screen[u["id"]] if (c == "own" and u["context"] == "review-page")
                      else default_hyp(u, c))
    f8 = export["summary"]["f8"]
    testlog(f8)
    assert f8["passes"] and f8["wer_exact"] == pytest.approx(0.486, abs=1e-3)
    assert problems(export, md) == [] and "**PASS**" in md


def test_checker_main_exit_codes(tmp_path, monkeypatch, capsys, testlog):
    export, md = make(repeat=1)
    (tmp_path / f"{NAME}.json").write_text(json.dumps(export))
    (tmp_path / f"{NAME}.md").write_text(md)
    (tmp_path / "README.md").write_text(README)
    (tmp_path / "manifest.json").write_text(json.dumps(fake_manifest()))
    monkeypatch.setattr(bench.proto, "BOOTSTRAP", DRAWS)  # main recomputes with the default draws
    export2 = bench.build_export(export["records"], export["rounds"], export["meta"], fake_manifest())
    (tmp_path / f"{NAME}.json").write_text(json.dumps(export2))
    (tmp_path / f"{NAME}.md").write_text(bench.markdown(export2, NAME))
    rc = checker.main([str(tmp_path / f"{NAME}.json"), "--readme", str(tmp_path / "README.md"),
                       "--manifest", str(tmp_path / "manifest.json")])
    out = capsys.readouterr().out
    testlog(rc, out)
    assert rc == checker.F8_FAIL_EXIT and "export valid; F8 not reproduced: FAIL" in out


MUTATIONS = {
    "f8 tolerance widened": lambda e: e["f8_threshold"].update(tolerance=0.5),
    "criterion edited": lambda e: e["criterion"].update(primary="anything"),
    "load threshold loosened": lambda e: e["threshold"].update(load_fraction=10.0),
    "a transcript edited": lambda e: e["records"][0]["requests"][0].update(text="edited words"),
    "a record dropped": lambda e: e["records"].pop(5),
    "a prompt swapped": lambda e: e["records"][1].update(prompt="capped_item"),
    "a reference edited": lambda e: e["records"][2].update(ref="edited"),
    "the verdict flipped": lambda e: e["summary"]["f8"].update(passes=True),
    "a WER edited": lambda e: e["summary"]["contexts"]["dictation"]["conditions"]["own"].update(wer_exact=0.1),
    "corpus hash changed": lambda e: e["corpus"].update(corpus_sha256="0" * 64),
    "a round's load missing": lambda e: e["rounds"][0].pop("load_after"),
    "a round missing": lambda e: e["rounds"].pop(),
    "latency edited": lambda e: e["latency"].update(status="measured", accepted_rounds=[]),
}


@pytest.mark.parametrize("what", list(MUTATIONS))
def test_checker_rejects(what, testlog):
    export, md = make()
    MUTATIONS[what](export)
    found = problems(export, md)
    testlog(what, found)
    assert found, what


def test_checker_rejects_markdown_and_readme_gaps(testlog):
    export, md = make()
    assert any("verdict" in p for p in problems(export, md.replace("**FAIL**", "")))
    assert any("dictation/own" in p for p in problems(export, md.replace("| dictation/own |", "| x |")))
    assert any("README" in p for p in problems(export, md, readme="nothing"))
    assert any(".md is missing" in p for p in problems(export, None))


def test_checker_rejects_a_manifest_that_is_not_the_code(testlog):
    export, md = make()
    m = fake_manifest()
    m["items"][3]["ref"] = "edited"
    found = problems(export, md, manifest=m)
    testlog(found)
    assert any(p.startswith("corpus:") for p in found)


def test_latency_is_blocked_on_a_loaded_host(testlog):
    export, md = make(m4_load=12.0)
    testlog(export["latency"]["status"], export["latency"]["accepted_rounds"])
    assert export["latency"]["status"] == "blocked" and problems(export, md) == []
