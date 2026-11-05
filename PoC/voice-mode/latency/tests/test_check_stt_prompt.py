# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The STT prompt bench's scoring and statistics (stt_prompt_bench.py) and its
checker (check_stt_prompt_results.py, latency_bench_screen_context_stt_prompt)
on synthetic exports, and the mutations the checker must reject.

Doubles, and why they are justified: the exports here are synthetic, built
by the real stt_prompt_bench.build_export and markdown from records whose
transcripts and loads the test chooses (the reference for "screen", the
spoken words for "none" and "other"; idle or loaded rounds). A real export
is 360 requests to voice-stt on gpu-server-002 and its loads are whatever
the hosts were doing, so it cannot show that the checker rejects a run
above the threshold or an edited transcript; the real export is checked by
the command in the milestone's Verification entry.
"""

import copy

import check_stt_prompt_results as checker
import guard
import pytest
import stt_prompt_bench as bench

NAME = "2026-11-03-test-stt-prompt"
README = f"see [the run](results/{NAME}.md)"


def host(load):
    return {"host": "m4", "at": 1.0, "loadavg": [load, load, load], "ncpu": 16, "memory_pressure": "normal",
            "memory_free_pct": 80}


def server(load, gpu=0):
    return {"host": "gpu-server-002.home.arpa", "at": 1.0, "loadavg": [load, load, load], "ncpu": 24,
            "gpus": [{"index": 0, "util_pct": 0, "mem_used_mib": 1, "mem_total_mib": 2},
                     {"index": 1, "util_pct": gpu, "mem_used_mib": 1, "mem_total_mib": 2}], "compute_apps": 2}


def make(repeat=3, m4_load=2.0, hyp=None, secs=None):
    """A synthetic export: hyp(utterance, condition) -> transcript; secs(condition, round) -> latency."""
    hyp = hyp or (lambda u, c: u["ref"] if c == "screen" else u["spoken"])
    secs = secs or (lambda c, r: 0.24 + (0.01 if c == "screen" else 0.0) + 0.001 * r)
    records = []
    for u in bench.utterances():
        for c in bench.CONDITIONS:
            reqs = [{"round": r, "secs": round(secs(c, r), 4), "text": hyp(u, c), "m4_load1": m4_load}
                    for r in range(1, repeat + 1)]
            rec = {"id": u["id"], "screen": u["screen"], "condition": c, "prompt": bench.prompt_for(u["screen"], c),
                   "ref": u["ref"], "spoken": u["spoken"], "voice": u["voice"], "audio_secs": 2.0, "requests": reqs}
            rec["transcript"] = reqs[0]["text"]
            rec["score"] = bench.score(rec["ref"], rec["transcript"])
            rec["repeats_differ"] = 0
            records.append(rec)
    rounds = [{"round": r, "load_before": host(m4_load), "server_before": server(2.0),
               "load_after": host(m4_load), "server_after": server(2.0), "started": 1.0, "finished": 2.0}
              for r in range(1, repeat + 1)]
    meta = {"host": "m4", "started": 1.0, "finished": 2.0, "stt_url": bench.STT_URL, "stt_model": bench.STT_MODEL,
            "repeat": repeat, "argv": []}
    export = bench.build_export(records, rounds, meta)
    return export, bench.markdown(export, NAME)


def problems(export, md, readme=README):
    return checker.check(export, md, readme, NAME)


# ----------------------------------------------------------------- scoring and statistics


def test_exact_tokens_keep_identifiers_whole_and_words_forgive_them():
    s = bench.score("Open capped_item in screen.py.", "Open capped item in screen dot py.")
    # capped_item→capped, +item, screen.py→screen, +dot, +py
    assert (s["ref_exact"], s["edits_exact"]) == (4, 5)
    assert (s["ref_words"], s["edits_words"]) == (6, 1)  # only "dot" is extra
    assert (s["ids"], s["ids_hit"]) == (2, 0)
    hit = bench.score("Open capped_item in screen.py.", "open Capped_Item in screen.py")
    assert hit["edits_exact"] == 0 and hit["ids_hit"] == 2  # case and edge punctuation do not count
    assert bench.ref_identifiers("Merge origin/agents into voice-campaign, VoiceCallResponder or BenchLock.") == [
        "origin/agents", "voice-campaign", "voicecallresponder", "benchlock"]
    assert bench.ref_identifiers("Is reprobuild still on dev?") == []


def test_wilcoxon_exact_p_values():
    assert bench.wilcoxon_p([1, 2, 3, 4, 5]) == pytest.approx(2 / 32)  # the most extreme of 32 sign patterns
    assert bench.wilcoxon_p([-1] * 6) == pytest.approx(2 / 64)
    assert bench.wilcoxon_p([0, 0, 0]) == 1.0
    assert bench.wilcoxon_p([1, -1]) == 1.0
    # Ties get midranks: |d| = 1,1,2,3 → ranks 1.5,1.5,3,4; W+ = 7 of 10 (mean 5); 10 of the 16
    # sign patterns have W+ ≤ 3 or ≥ 7.
    assert bench.wilcoxon_p([1, 1, -2, 3]) == pytest.approx(10 / 16)
    assert bench.wilcoxon_p([1, 1, -2]) == 1.0  # W+ = 3, exactly the mean


def test_bootstrap_is_deterministic():
    stat = lambda idx: sum(idx) / len(idx)  # noqa: E731
    assert bench.bootstrap_ci(20, stat, draws=500) == bench.bootstrap_ci(20, stat, draws=500)
    lo, hi = bench.bootstrap_ci(20, stat, draws=500)
    assert lo < 9.5 < hi


def test_prompts_are_the_conductors():
    from screen import identifiers, stt_prompt

    for i, scr in enumerate(bench.SCREENS):
        assert bench.prompt_for(i, "none") is None
        assert bench.prompt_for(i, "screen") == stt_prompt(identifiers(scr["lines"])[:40])
        other = bench.prompt_for(i, "other")
        assert other == bench.screen_prompt(bench.SCREENS[(i + bench.OTHER_SHIFT) % len(bench.SCREENS)])
        assert other != bench.prompt_for(i, "screen")
    # Every utterance's identifiers are on its screen: the prompt can carry them.
    assert len(bench.utterances()) >= 30


# ----------------------------------------------------------------- the checker


def test_a_complete_export_passes_and_loaded_latency_is_blocked():
    export, md = make(m4_load=20.0)
    assert problems(export, md) == []
    assert export["latency"]["status"] == "blocked" and export["latency"]["accepted_rounds"] == []
    s = export["summary"]
    assert s["conditions"]["screen"]["wer_exact"] == 0.0
    assert s["conditions"]["none"]["wer_exact"] > 0.3
    assert s["paired"]["screen-none exact"]["wilcoxon_p"] < 0.001
    assert "BLOCKED" in md


def test_idle_rounds_give_a_measured_latency():
    export, md = make(m4_load=2.0)
    assert problems(export, md) == []
    lat = export["latency"]
    assert lat["status"] == "measured" and lat["accepted_rounds"] == [1, 2, 3]
    assert lat["paired"]["screen-none"]["median_difference"] == pytest.approx(0.01)


def test_fewer_idle_rounds_than_the_minimum_block_latency():
    export, md = make(repeat=3, m4_load=2.0)
    export["rounds"][1]["load_after"] = host(6.2)
    export["latency"] = bench.latency(export["records"], export["rounds"], guard.IdleThreshold())
    assert export["latency"]["status"] == "blocked" and export["latency"]["accepted_rounds"] == [1, 3]


MUTATIONS = {
    "an edited transcript": lambda e: e["records"][4].update(transcript="something else"),
    "an edited score": lambda e: e["records"][3]["score"].update(edits_exact=0),
    "an edited round-1 request": lambda e: e["records"][7]["requests"][0].update(text="Open the thing."),
    "a missing record": lambda e: e["records"].pop(10),
    "a missing round": lambda e: [r["requests"].pop() for r in e["records"][:1]],
    "an unrecorded m4 load": lambda e: e["rounds"][0].pop("load_after"),
    "an unrecorded server load": lambda e: e["rounds"][2].update(server_before={"host": "x", "error": "ssh"}),
    "a request without its m4 load": lambda e: e["records"][3]["requests"][1].pop("m4_load1"),
    "the own screen's prompt for other": lambda e: e["records"][2].update(prompt=e["records"][1]["prompt"]),
    "a changed reference": lambda e: e["records"][0].update(ref="Open it."),
    "a changed screen": lambda e: e["screens"][0]["lines"].append("extra_identifier_here"),
    "a changed criterion": lambda e: e["criterion"].update(primary="word WER"),
    "a loosened threshold": lambda e: e["threshold"].update(load_fraction=0.5),
    "an edited summary": lambda e: e["summary"]["conditions"]["none"].update(wer_exact=0.1),
    "a better p-value": lambda e: e["summary"]["paired"]["other-none exact"].update(wilcoxon_p=0.001),
    "latency measured on loaded rounds": lambda e: e["latency"].update(status="measured", accepted_rounds=[1, 2, 3]),
    "a wrong repeat count": lambda e: e["meta"].update(repeat=4),
    "a hidden repeat difference": lambda e: e["records"][5]["requests"][2].update(text="different"),
}


@pytest.mark.parametrize("what", sorted(MUTATIONS))
def test_mutations_fail(what):
    export, md = make(m4_load=20.0)
    bad = copy.deepcopy(export)
    MUTATIONS[what](bad)
    assert problems(bad, md), what


def test_markdown_and_readme_are_checked():
    export, md = make(m4_load=20.0)
    assert any("is missing" in p for p in problems(export, None))
    assert any("no row for round 2" in p for p in problems(export, md.replace("\n| 2 | ", "\n| two | ")))
    assert any("no row for condition other" in p for p in problems(export, md.replace("\n| other | ", "\n| x | ")))
    wer = f"{export['summary']['conditions']['none']['wer_exact']:.3f}"
    assert any("does not show its exact WER" in p for p in problems(export, md.replace(f"| none | {wer}", "| none | 0.001")))
    # A formatter's padding (prettier aligns the tables) is fine.
    assert problems(export, md.replace("\n| none | ", "\n| none     | ").replace("\n| 2 | ", "\n|   2 | ")) == []
    assert any("does not link" in p for p in problems(export, md, readme="nothing here"))
