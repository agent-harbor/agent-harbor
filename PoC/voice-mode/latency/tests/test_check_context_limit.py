# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""check_context_limit.py (VMP-M6a) on synthetic context-limit exports.

A complete export passes; each mutation a careless or dishonest export could
carry fails with its own named problem: an unclean follow-up, memory not
back, an OOM without the release, a loosened criterion or threshold, a
missing trial, a second process on GPU 0, a shared talker, an edited
summary, another deploy, a missing README link or limit line, an overloaded
talker host. m4's load is recorded but not required (the subject is GPU
memory), so a loaded m4 still passes.

Doubles, and why each is justified: the exports are synthetic, built from
the records context_limit.py writes (`trial()`, `one_session()`), with the
real summarize() and markdown(). A real export is 15 trials of two talker
sessions each on gpu-server-002, whose loads and OOMs a test cannot choose.
The READMEs are files under tmp_path, so a test can drop a link.
"""

import copy
import json
import subprocess
import sys
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

import check_context_limit as check  # noqa: E402
import context_limit as cl  # noqa: E402
import guard  # noqa: E402

MIB = 2**20
BASE = 19_000 * MIB
DEPLOY = {"status": "ok", "model": "minicpm-o-4.5", "clients": 0, "started": "2026-11-03T07:00:00Z",
          "sources": {"server.py": "aaaaaaaaaaaa"}, "gpu_memory": {"allocated": BASE, "reserved": BASE}}


def health(allocated=BASE, clients=0, started=DEPLOY["started"]):
    return dict(copy.deepcopy(DEPLOY), clients=clients, started=started,
                gpu_memory={"allocated": allocated, "reserved": allocated + 500 * MIB})


def session(ok: bool, tokens: int | None):
    timings = [{"stage": "queue_wait", "secs": 0.0}]
    if ok:
        timings += [{"stage": "context_prefill", "secs": 0.2, "tokens": tokens},
                    {"stage": "first_audio", "secs": 0.6}]
        return {"timings": timings, "status": "completed", "error": None, "text": "Hi.", "audio_s": 1.5,
                "clients_max": 1, "secs": 2.0, "health_connected": health(BASE + 300 * MIB, clients=1)}
    timings += [{"stage": "oom_recovery", "secs": 0.0, "dropped": 0},
                {"stage": "gpu_state_released", "secs": 0.3, "job": "commit",
                 "allocated_before": BASE + 2000 * MIB, "allocated_after": BASE}]
    return {"timings": timings, "status": "failed", "text": "", "audio_s": 0.0, "clients_max": 1, "secs": 3.0,
            "error": "CUDA out of memory. Tried to allocate 214.00 MiB.", "health_connected": health(clients=1)}


def trial(ctx, rep):
    ok = ctx < 8000
    m4 = {"loadavg": [6.5, 6.0, 5.0], "ncpu": 16, "memory_pressure": "normal"}
    server = {"host": "gpu-server-002", "loadavg": [3.0, 3.0, 3.0], "ncpu": 24,
              "gpus": [{"index": 0, "util_pct": 0, "mem_used_mib": 20000, "mem_total_mib": 24576},
                       {"index": 1, "util_pct": 0, "mem_used_mib": 3600, "mem_total_mib": 24576}], "compute_apps": 3}
    return {"context": ctx, "rep": rep, "started": "2026-11-03T07:10:00Z", "load_before": m4, "load_after": m4,
            "server_before": server, "server_after": server, "gpu0_apps": {"pids": [42], "used_mib": [20000]},
            "health_before": health(), "reasons": [], "session": session(ok, ctx + 900 if ok else None),
            "health_after": health(BASE + MIB), "follow_up": session(True, 900), "health_final": health()}


def export(trials=None):
    trials = trials if trials is not None else [trial(c, r) for c in cl.DEFAULT_CONTEXTS for r in (1, 2, 3)]
    doc = {"schema": cl.SCHEMA, "started": "2026-11-03T07:05:00Z", "talker": "ws://x:8770/v1/realtime",
           "talker_host": "gpu-server-002", "deploy": copy.deepcopy(DEPLOY), "criterion": copy.deepcopy(cl.CRITERION),
           "threshold": guard.IdleThreshold().as_dict(), "contexts": list(cl.DEFAULT_CONTEXTS), "repeat": 3,
           "utterance": cl.UTTERANCE, "follow_up_utterance": cl.FOLLOW_UP, "trials": trials}
    doc["summary"] = cl.summarize(trials, cl.CRITERION["memory_tolerance_bytes"])
    return doc


def write(tmp_path, doc, md=None, link=True):
    path = tmp_path / "2026-11-03-gpu-server-002-context-limit.json"
    path.write_text(json.dumps(doc))
    path.with_suffix(".md").write_text(cl.markdown(doc) if md is None else md)
    readmes = []
    for name in ("latency", "talker"):
        (tmp_path / name).mkdir(exist_ok=True)
        r = tmp_path / name / "README.md"
        r.write_text(f"see [results](results/{path.with_suffix('.md').name})\n" if link else "no link\n")
        readmes.append(r)
    return path, readmes


def problems(tmp_path, doc, **kw):
    path, readmes = write(tmp_path, doc, **kw)
    return check.check(path, readmes)


def test_a_complete_export_passes(tmp_path):
    doc = export()
    assert problems(tmp_path, doc) == []
    s = doc["summary"]
    assert s["limit"] == 6000 and s["first_failing"] == 8000 and s["all_clean"]
    assert s["contexts"]["8000"] == {"runs": 3, "answered": 0, "oom": 3, "clean": 3, "follow_up_clean": 3,
                                     "memory_back": 3, "kv_tokens": None}


def test_a_loaded_m4_still_passes(tmp_path):
    doc = export()
    for t in doc["trials"]:
        t["load_before"]["loadavg"] = [30.0, 30.0, 30.0]
    assert guard.IdleThreshold().host_reasons(doc["trials"][0]["load_before"], "before")  # premise: over 4.0
    assert problems(tmp_path, doc) == []


def resummarize(doc):
    doc["summary"] = cl.summarize(doc["trials"], cl.CRITERION["memory_tolerance_bytes"])
    return doc


def one(doc, ctx=8000, rep=2):
    return next(t for t in doc["trials"] if t["context"] == ctx and t["rep"] == rep)


MUTATIONS = {
    "follow-up recovered": (lambda d: one(d)["follow_up"]["timings"].append({"stage": "oom_recovery"}),
                            "follow-up session was not clean"),
    "follow-up replayed": (lambda d: one(d, 2000, 1)["follow_up"]["timings"].append({"stage": "replay"}),
                           "follow-up session was not clean"),
    "memory not back": (lambda d: one(d)["health_after"]["gpu_memory"].update(allocated=BASE + 2000 * MIB),
                        "GPU memory not back"),
    "memory not back after the follow-up": (
        lambda d: one(d)["health_final"]["gpu_memory"].update(allocated=BASE + 33 * MIB), "GPU memory not back"),
    "oom without release": (lambda d: one(d)["session"]["timings"].pop(), "without gpu_state_released"),
    "neither answered nor oom": (lambda d: one(d)["session"].update(error="connection reset"),
                                 "neither answered nor ran out of memory"),
    "loosened tolerance": (lambda d: d["criterion"].update(memory_tolerance_bytes=4 * 2**30),
                           "criterion is not"),
    "loosened threshold": (lambda d: d["threshold"].update(server_load_fraction=4.0), "idle threshold"),
    "missing trial": (lambda d: d["trials"].remove(one(d, 4000, 3)), "context 4000 repeat 3: 0 trials"),
    "two repeats": (lambda d: d.update(repeat=2), "need at least 3"),
    "second process on GPU 0": (lambda d: one(d)["gpu0_apps"].update(pids=[42, 77]), "2 compute processes"),
    "a client before": (lambda d: one(d)["health_before"].update(clients=1), "other client(s) before"),
    "a second client during": (lambda d: one(d)["session"].update(clients_max=2), "saw 2 clients"),
    "talker host loaded": (lambda d: one(d)["server_before"].update(loadavg=[30.0, 30.0, 30.0]),
                           "talker host load before"),
    "GPU busy": (lambda d: one(d)["server_before"]["gpus"][0].update(util_pct=60), "GPU busy"),
    "no load after": (lambda d: one(d).pop("load_after"), "load_after not recorded"),
    "another deploy": (lambda d: one(d)["health_final"].update(started="2026-11-03T08:00:00Z"), "another deploy"),
    "old talker": (lambda d: d["deploy"].pop("gpu_memory"), "does not report gpu_memory"),
    "not run": (lambda d: one(d).update(reasons=["talker had 1 other client(s) before the run"]), "not run"),
}


@pytest.mark.parametrize("name", MUTATIONS)
def test_a_mutation_fails(tmp_path, name):
    doc = export()
    mutate, expected = MUTATIONS[name]
    mutate(doc)
    resummarize(doc)
    found = problems(tmp_path, doc)
    assert any(expected in p for p in found), found


def test_an_edited_summary_fails(tmp_path):
    doc = export()
    doc["summary"]["limit"] = 8000
    found = problems(tmp_path, doc)
    assert any("summary does not match" in p for p in found), found


def test_a_markdown_without_the_limit_or_a_row_fails(tmp_path):
    doc = export()
    md = cl.markdown(doc)
    found = problems(tmp_path, doc, md=md.replace("Limit: 6000 tokens", "Limit: unknown"))
    assert any("does not state the limit" in p for p in found), found
    rows = [ln for ln in md.splitlines() if not ln.startswith("| 3000 | 3 | 3 |")]
    found = problems(tmp_path, doc, md="\n".join(rows))
    assert any("no results row for context 3000" in p for p in found), found


def test_readmes_must_link_the_results(tmp_path):
    found = problems(tmp_path, export(), link=False)
    assert sum("does not link" in p for p in found) == 2, found


def test_the_checker_exits_1_on_problems_and_0_on_a_clean_file(tmp_path, monkeypatch):
    doc = export()
    path, readmes = write(tmp_path, doc)
    monkeypatch.setattr(check, "READMES", tuple(readmes))
    monkeypatch.setattr(check.check, "__defaults__", (tuple(readmes),))
    assert check.main([str(path)]) == 0
    one(doc)["follow_up"]["timings"].append({"stage": "replay"})
    path.write_text(json.dumps(resummarize(doc)))
    assert check.main([str(path)]) == 1


# Run in a child interpreter started with -S, which has no site-packages at
# all (so no numpy, scipy, soundfile or websockets, whatever venv runs the
# tests): the checker, like check_results.py and check_stt_prompt_results.py,
# must work under a plain python3, and must not import the bench's heavy
# dependencies just to recompute the verdicts.
STDLIB_ONLY = """
import json, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import check_context_limit as check
found = check.check(Path(sys.argv[2]), json.loads(sys.argv[3]))
heavy = sorted({"numpy", "scipy", "soundfile", "websockets"} & set(sys.modules))
print(json.dumps({"problems": found, "heavy": heavy}))
"""


def test_the_checker_runs_on_the_standard_library_alone(tmp_path):
    doc = export()
    path, readmes = write(tmp_path, doc)
    run = lambda: subprocess.run(  # noqa: E731
        [sys.executable, "-S", "-c", STDLIB_ONLY, str(HERE.parent), str(path), json.dumps([str(r) for r in readmes])],
        capture_output=True, text=True, timeout=60)
    r = run()
    assert r.returncode == 0, r.stderr
    assert json.loads(r.stdout) == {"problems": [], "heavy": []}
    one(doc)["follow_up"]["timings"].append({"stage": "replay"})
    path.write_text(json.dumps(resummarize(doc)))
    r = run()
    assert r.returncode == 0, r.stderr
    assert any("follow-up session was not clean" in p for p in json.loads(r.stdout)["problems"])
