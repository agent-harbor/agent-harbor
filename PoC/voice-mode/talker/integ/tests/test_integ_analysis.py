# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The study's analysis (integ_analysis.py): CER, the verdict's gates, the
validity conditions with a negative control for each, the spike's memory
decomposition on the committed spike exports, and the peak attribution.
No mocks: the inputs are the synthetic raw record of synthetic.py (a
fixture shaped like a real run's) and the spike's real exports."""

from __future__ import annotations

import json
from pathlib import Path

import pytest
import synthetic

import integ_analysis as ia
import integ_decode as idc

SPIKE = Path(ia.HERE).parent / "spike" / "results"


def crit(doc, name):
    return next(c for c in doc["verdict"]["criteria"] if c["criterion"] == name)


def test_normalize_and_cer():
    assert ia.normalize("Sure, let me check!") == "sure let me check"
    assert ia.normalize("What’s  up?\n") == "what s up"
    assert ia.cer_of("Sure, let me check.", "sure let me check")["cer"] == 0.0
    c = ia.cer_of("abcd", "abed")
    assert (c["edits"], c["ref_chars"], c["cer"]) == (1, 4, 0.25)
    assert ia.cer_of("", "x")["cer"] is None
    assert ia.corpus_cer([{"edits": 1, "ref_chars": 4}, {"edits": 1, "ref_chars": 6}]) == 0.2


def test_synthetic_run_passes_clean(testlog):
    doc = ia.export(synthetic.raw(), "0" * 40)
    testlog(json.dumps(doc["verdict"], indent=1))
    assert doc["validity"] == []
    assert doc["verdict"]["verdict"] == "pass"
    g, e = doc["summary"]["arms"]["graph"], doc["summary"]["arms"]["eager"]
    assert g["replies"] == e["replies"] == 40 and g["cer"] == 0.0 and g["stalls"] == 0
    assert g["rtf"]["median"] == pytest.approx(3.0, abs=0.05) and e["rtf"]["median"] == pytest.approx(2.0, abs=0.05)
    assert g["tts_ms_per_token"]["median"] == pytest.approx(4.0)
    assert doc["summary"]["memory"]["extra_bytes"] == 110_000_000
    assert doc["summary"]["memory"]["context"]["4000"]["answered"] == 3
    assert doc["summary"]["prompts_with_one_text"] == 10
    md = ia.render_md(doc)
    assert ia.GENERATED_END in md and "**pass**" in md


def test_cer_margin_gate():
    doc = ia.export(synthetic.raw(graph_hyp_suffix=" and more words"), "0" * 40)
    assert not crit(doc, "cer_graph_minus_eager")["holds"]
    assert doc["verdict"]["verdict"] == "fail"


def test_small_cer_difference_within_margin():
    r = synthetic.raw()
    wav = next(x["wav"] for b in r["blocks"] if b["arm"] == "graph" for x in b["replies"])
    r["stt"]["results"][wav]["text"] += " x"
    doc = ia.export(r, "0" * 40)
    c = crit(doc, "cer_graph_minus_eager")
    assert 0 < c["value"] <= 0.03 and c["holds"]


def test_speed_regression_fails_gate():
    doc = ia.export(synthetic.raw(eager_rtf=3.0, graph_rtf=2.0), "0" * 40)
    assert not crit(doc, "rtf_median_graph_minus_eager")["holds"]
    assert doc["verdict"]["verdict"] == "fail"


def test_ab_bar_is_reported_not_gated():
    doc = ia.export(synthetic.raw(eager_rtf=0.7, graph_rtf=0.9), "0" * 40)
    assert not crit(doc, "graph_rtf_p10")["holds"]
    assert doc["verdict"]["ab_bar_holds"] is False
    assert doc["verdict"]["verdict"] == "pass"


def test_memory_gate():
    r = synthetic.raw()
    r["install"]["memory_delta"]["reserved"] = 150_000_001
    assert not crit(ia.export(r, "0" * 40), "install_extra_bytes")["holds"]


def test_context_gate_counts_oom():
    r = synthetic.raw()
    r["context_checks"][1]["reply"]["timings"].append({"stage": "oom_recovery"})
    doc = ia.export(r, "0" * 40)
    assert doc["summary"]["memory"]["context"]["4000"] == {"runs": 3, "answered": 2, "oom": 1,
                                                           "kv_tokens": [4824, 4824, 4824]}
    assert not crit(doc, "context_4000_answered")["holds"]


def test_load_not_reached():
    r = synthetic.raw()
    for b in r["blocks"]:
        b["load_samples"] = [[0.0, 10.0, 10.0, 10.0]]
    assert ia.export(r, "0" * 40)["verdict"]["verdict"] == "pass_load_not_reached"


def test_stalls_counted_and_gated():
    r = synthetic.raw()
    blk = next(b for b in r["blocks"] if b["arm"] == "graph")
    blk["replies"][0]["chunks"][2][0] += 1.0  # a delta 1 s late
    doc = ia.export(r, "0" * 40)
    assert doc["summary"]["arms"]["graph"]["stalls"] == 1
    assert not crit(doc, "stalls_graph_minus_eager")["holds"] and not crit(doc, "graph_stalls")["holds"]


# ---- validity: each condition and its negative control --------------------

def mutate_validity(fn) -> list[str]:
    r = synthetic.raw()
    fn(r)
    return ia.validity(r, r["prereg"])


@pytest.mark.parametrize("name,fn,needle", [
    ("prerun", lambda r: r["prerun"].update(exit_code=1), "pre-run check"),
    ("image prereg", lambda r: r["prerun"]["result"]["observed"].update(prereg_sha256="x"), "image's prereg.json"),
    ("sources", lambda r: r["events"][0]["sources"].update({"minicpm.py": "f" * 64}), "other sources"),
    ("cache len", lambda r: r["install"].update(max_cache_len=4096), "max_cache_len"),
    ("not compiled", lambda r: r["install"].update(compiled=False), "not compiled"),
    ("no graphs", lambda r: r["install"]["selfcheck"].update(ok=False, graph_launches_per_step=0.0), "self-check"),
    ("block order", lambda r: r["blocks"].reverse(), "blocks"),
    ("lock", lambda r: r["blocks"][3].update(lock_held_by_driver=False), "gpu2 lock"),
    ("clients", lambda r: r["blocks"][2]["health_before"].update(clients=1), "health clients"),
    ("health sources", lambda r: r["blocks"][0]["health_before"]["sources"].update({"server.py": "0" * 12}),
     "health sources"),
    ("arm file", lambda r: r["blocks"][1].update(arm_file="eager"), "arm file"),
    ("container", lambda r: r["blocks"][5]["cgroup_end"].update(id="d" * 64), "container changed"),
    ("record arm", lambda r: r["events"][15].update(arm="eager"), "ran arm"),
    ("record text", lambda r: r["events"][6].update(text="something else"), "client heard"),
    ("eager used graph", lambda r: r["events"][4].update(generators=1), "eager-arm reply used"),
    ("graph without steps", lambda r: next(e for e in r["events"][3:] if e.get("arm") == "graph").update(
        graph_steps=0), "no graph step"),
    ("record count", lambda r: r["events"].pop(), "study records"),
    ("unlogged", lambda r: r["log_lines"].pop(), "not in the talker log"),
    ("no transcript", lambda r: r["stt"]["results"].pop(next(iter(r["stt"]["results"]))), "no transcript"),
    ("stt model", lambda r: r["stt"].update(model="tiny"), "STT ran"),
])
def test_validity_negative_controls(name, fn, needle):
    assert mutate_validity(lambda r: None) == []
    problems = mutate_validity(fn)
    assert any(needle in p for p in problems), (name, problems)


def test_invalid_export_says_invalid():
    r = synthetic.raw()
    r["install"]["compiled"] = False
    assert ia.export(r, "0" * 40)["verdict"]["verdict"] == "invalid"


# ---- memory ------------------------------------------------------------------

@pytest.mark.parametrize("name", ["2026-11-27-tts-decode-spike-rerun", "2026-11-26-tts-decode-spike"])
def test_spike_memory_decomposition_sums_to_the_spike_figure(name, testlog):
    spike = json.loads((SPIKE / f"{name}.json").read_text())
    d = ia.spike_memory_decomposition(spike, ia.load_prereg()[0]["memory"]["tts_config"])
    testlog(json.dumps(d, indent=1))
    assert d["sum"] == d["extra_peak_bytes"] == spike["summary"]["extra_peak_bytes"]
    assert d["parts"]["cache"] == 251_658_240
    assert d["parts"]["head"] == 10_079_232
    assert d["parts"]["buffers"] == 2048  # four 512-byte blocks
    assert d["parts"]["fragmentation"] == 598_092_800


def test_cache_size_at_the_registered_length():
    cfg = ia.load_prereg()[0]["memory"]["tts_config"]
    assert ia.tts_cache_bytes(cfg["layers"], cfg["kv_heads"], cfg["head_dim"], 1024) == 62_914_560


def test_attribute_peak_finds_the_peak_and_its_blocks():
    f = [{"filename": "/x/conv.py", "line": 3, "name": "forward"}]
    trace = [{"action": "alloc", "addr": 1, "size": 100, "frames": f},
             {"action": "alloc", "addr": 2, "size": 1000, "frames": f},
             {"action": "segment_alloc", "addr": 9, "size": 5000},
             {"action": "free_completed", "addr": 2, "size": 1000},
             {"action": "alloc", "addr": 3, "size": 50, "frames": []}]
    a = idc.attribute_peak(trace, allocated_now=10_150)
    assert a["allocated_at_trace_start"] == 10_000
    assert a["peak_allocated"] == 11_100 and a["peak_index"] == 1 and a["peak_over_start"] == 1100
    assert [b["size"] for b in a["largest_live_at_peak"]] == [1000, 100]
    assert a["largest_live_at_peak"][0]["frames"] == ["conv.py:3 forward"]


def test_attribute_peak_empty_trace():
    a = idc.attribute_peak([], allocated_now=5)
    assert a["peak_allocated"] == 5 and a["largest_live_at_peak"] == []
