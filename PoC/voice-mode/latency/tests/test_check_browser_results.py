# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""check_browser_results.py and browser_bench's export (VMP-M7) on synthetic
exports.

A complete functional (local-test) export passes, and a measurement export
passes only when the conductor host was idle; each mutation a careless or
dishonest export could carry fails with its own named problem: an edited
stage or "from the true end" value, stages out of order, a true end that is
not the onset plus the speech, a missing or duplicated run, a real
microphone, the browser running CoreAudio IO, no per-process monitor
samples, missing silent-output switches, an unrecorded load, a loaded host on
a measurement, a loosened criterion or threshold, a wrong kind, a functional
export claiming to be a measurement, a captured reply that does not match,
a wrong caption, an edited summary, a missing markdown row or README link.
A diagnostic provider export (--any-load) passes at any load only while it
says, in its note and markdown, that it is not a latency measurement; a
provider run whose page was not signed in, and a transcript carrying an
e-mail address, fail.

Doubles, and why each is justified: the runs are synthetic records in the
shape browser_bench.compact() makes from the driver's report (a real run is
a Chromium launch per utterance, and a test cannot choose its load or make
it fail in a chosen way); the export, its summary and its markdown are the
real build_export(), summarize() and markdown(). The README is a file under
tmp_path, so a test can drop the link. The real export against the local
page is checked by the command pointer in the milestone (check_browser_results
on results/2026-11-03-m4-browser-local.json).
"""

import copy
import json
import sys
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

import browser_bench as bb  # noqa: E402
import check_browser_results as check  # noqa: E402

STAMP = "20261103-test"
T0 = 1793700000.0
IDLE = {"host": "m4", "at": T0, "loadavg": [2.5, 3.0, 3.5], "ncpu": 16, "memory_pressure": "normal"}
BUSY = dict(IDLE, loadavg=[18.0, 15.0, 12.0])


def run(service: str, utt: str, rep: int, load=IDLE, first=0.95, any_load=False) -> dict:
    t = T0 + 100 * (list(bb.UTTERANCES).index(utt) * 10 + rep)
    speech = 1.84
    stages = {"mic_opened": t + 0.3, "input_onset": t + 2.0, "true_speech_end": round(t + 2.0 + speech, 3),
              "input_last_audible": round(t + 2.0 + speech + 0.04, 3),
              "reply_first_audible": round(t + 2.0 + speech + first, 3),
              "reply_last_audible": round(t + 2.0 + speech + first + 2.4, 3)}
    end = stages["true_speech_end"]
    r = {
        "name": f"{STAMP}-{service}-{utt}-r{rep}", "service": service, "utt": utt, "repeat": rep, "attempt": 1,
        "rc": 0, "wall": 9.0, "load_before": copy.deepcopy(load), "load_after": copy.deepcopy(load),
        "ok": True, "problems": [], "login": None if service == "local-test" else "authenticated",
        "profile_source": None if service == "local-test" else {"kind": "managed", "store": "root"},
        "speech_s": speech, "stages": stages,
        "from_true_end": {k: round(stages[k] - end, 3) for k in bb.FROM_END_KEYS},
        "reply_audible_s": 2.4,
        "reply_match": {"correlation": 0.99, "lagS": 0.0, "capturedS": 2.4, "referenceS": 2.4, "reference": "r.wav"}
        if service == "local-test" else None,
        "reply_sources": ["webaudio"],
        "transcript": {"user": None, "assistant": bb.LOCAL_REPLY if service == "local-test" else "Hello."},
        "controls_verification": {"status": "verified" if service == "local-test" else "unverified", "source": "x"},
        "evidence": {"microphone_labels": ["Fake Default Audio Input"], "no_real_audio_device": True,
                     "audio_processes_available": True, "audio_process_samples": 40, "host_audio_processes": [],
                     "args": ["--use-fake-device-for-media-stream", "--mute-audio", "--disable-audio-output"],
                     "recorder": "worklet", "headless": True},
    }
    r["rejected"] = bb.run_reasons(bb.guard.IdleThreshold(), bb.kind_of(service, any_load), r)
    r["accepted"] = not r["rejected"]
    return r


def export(tmp_path: Path, service="local-test", load=IDLE, mutate=None, mutate_md=None, readme=True,
           any_load=False):
    runs = [run(service, u, k, load, any_load=any_load) for u in bb.UTTERANCES for k in (1, 2, 3)]
    doc = bb.build_export(service, STAMP, 3, runs, created="2026-11-03T14:00:00+0200", any_load=any_load)
    if mutate:
        mutate(doc)
    stem = tmp_path / "results" / f"2026-11-03-m4-browser-{service}"
    stem.parent.mkdir(parents=True, exist_ok=True)
    stem.with_suffix(".json").write_text(json.dumps(doc, indent=1))
    md = bb.markdown(doc)
    stem.with_suffix(".md").write_text(mutate_md(md) if mutate_md else md)
    rd = tmp_path / "README.md"
    rd.write_text(f"see [x](results/{stem.name}.md)\n" if readme else "nothing\n")
    return check.check(stem.with_suffix(".json"), rd)


def test_a_complete_functional_export_passes(tmp_path):
    assert export(tmp_path) == []


def test_a_functional_export_does_not_need_an_idle_host(tmp_path):
    # Load is recorded, not required: the local page's latency is its own constant.
    assert export(tmp_path, load=BUSY) == []


def test_a_measurement_export_passes_only_on_an_idle_host(tmp_path):
    assert export(tmp_path, service="chatgpt") == []
    # Built from runs the bench itself rejected (busy host), the export has no accepted runs.
    problems = export(tmp_path, service="chatgpt", load=BUSY)
    assert any("smalltalk repeat 1: 0 accepted runs" in p for p in problems)


def test_a_loaded_run_smuggled_into_a_measurement_fails(tmp_path):
    def smuggle(doc):
        doc["runs"][0]["load_after"] = copy.deepcopy(BUSY)
    problems = export(tmp_path, service="gemini", mutate=smuggle)
    assert any("conductor host load after 18.00 > 4.00" in p for p in problems)


def test_a_diagnostic_provider_export_passes_at_any_load_and_says_so(tmp_path):
    assert export(tmp_path, service="grok", load=BUSY, any_load=True) == []
    problems = export(tmp_path, service="grok", load=BUSY, any_load=True,
                      mutate=lambda doc: doc.update(note="diagnostic"))
    assert any("must say it is not a latency measurement" in p for p in problems)
    problems = export(tmp_path, service="grok", load=BUSY, any_load=True,
                      mutate_md=lambda md: md.replace("**Not a latency measurement**", "Latency"))
    assert any("does not say the diagnostic run is not a latency measurement" in p for p in problems)
    # Relabelled as a measurement, the loaded runs fail the idle threshold.
    problems = export(tmp_path, service="grok", load=BUSY, any_load=True,
                      mutate=lambda doc: doc.update(kind="measurement", note=bb.NOTES["measurement"]))
    assert any("conductor host load before 18.00 > 4.00" in p for p in problems)
    # The local page has no diagnostic kind.
    assert any("kind 'diagnostic'" in p for p in export(tmp_path, mutate=lambda doc: doc.update(kind="diagnostic")))


def test_a_provider_run_must_be_signed_in(tmp_path):
    problems = export(tmp_path, service="grok", load=BUSY, any_load=True,
                      mutate=first_run(lambda r: r.update(login="not_authenticated")))
    assert any("was not signed in (login check: not_authenticated)" in p for p in problems)
    t = bb.guard.IdleThreshold()
    signed_out = run("chatgpt", "question", 1)
    signed_out["login"] = "unknown"
    assert any("not signed in" in r for r in bb.run_reasons(t, "measurement", signed_out))


def test_a_provider_run_must_record_the_engine_store_it_used(tmp_path):
    # A run without the driver's profile record (an older driver, which read
    # the profile's Default/ directly) is not accepted.
    problems = export(tmp_path, service="grok", load=BUSY, any_load=True,
                      mutate=first_run(lambda r: r.pop("profile_source")))
    assert any("is not recorded as the engine's session store" in p for p in problems)
    t = bb.guard.IdleThreshold()
    for source, ok in (({"kind": "managed", "store": "root"}, True), ({"kind": "managed", "store": "default"}, True),
                       ({"kind": "profile-dir"}, True), ({"kind": "managed", "store": "Default/Cookies"}, False),
                       ({"kind": "managed"}, False)):
        r = run("grok", "question", 1, load=BUSY, any_load=True)
        r["profile_source"] = source
        assert (bb.run_reasons(t, "diagnostic", r) == []) is ok, source
    # The local page uses no profile.
    assert bb.run_reasons(t, "functional", run("local-test", "question", 1)) == []


def test_a_transcript_with_an_account_identifier_fails(tmp_path):
    problems = export(tmp_path, service="grok", any_load=True,
                      mutate=first_run(lambda r: r["transcript"].update(user="hi, user.name@example.test here")))
    assert any("user transcript carries an e-mail address" in p for p in problems)


def first_run(f):
    def m(doc):
        f(doc["runs"][0])
    return m


@pytest.mark.parametrize("mutation, expected", [
    (first_run(lambda r: r["from_true_end"].update(reply_first_audible=0.5)),
     "from_true_end.reply_first_audible 0.5 is not"),
    (first_run(lambda r: r["stages"].update(reply_first_audible=r["stages"]["true_speech_end"] - 0.1)),
     "true_speech_end"),
    (first_run(lambda r: r["stages"].update(true_speech_end=r["stages"]["true_speech_end"] + 0.2)),
     "true_speech_end is not input_onset + speech_s"),
    (first_run(lambda r: r["stages"].pop("mic_opened")), "stages missing: mic_opened"),
    (first_run(lambda r: r["evidence"].update(microphone_labels=["MacBook Pro Microphone"])),
     "microphone not the fake device"),
    (first_run(lambda r: r["evidence"].update(no_real_audio_device=False)),
     "not shown that no real audio device ran"),
    (first_run(lambda r: r["evidence"].update(audio_process_samples=0)),
     "per-process audio monitor did not sample"),
    (first_run(lambda r: r["evidence"].update(args=["--mute-audio"])), "silent-output switches"),
    (first_run(lambda r: r.pop("load_before")), "load_before not recorded"),
    (first_run(lambda r: r.update(ok=False, problems=["no audible reply was captured"])),
     "no audible reply was captured"),
    (first_run(lambda r: r.update(rc=1)), "driver exit 1"),
    (first_run(lambda r: r["reply_match"].update(correlation=0.3)), "does not match the page's reply"),
    (first_run(lambda r: r["transcript"].update(assistant="something else")), "caption is not its reply text"),
    (first_run(lambda r: r.update(service="grok")), "service 'grok'"),
    (first_run(lambda r: r.update(name="other-name")), "not the bench's run name"),
    (lambda doc: doc["runs"].pop(), "long repeat 3: 0 accepted runs"),
    (lambda doc: doc["runs"].append(copy.deepcopy(doc["runs"][0])), "smalltalk repeat 1: 2 accepted runs"),
    (lambda doc: doc["criterion"].update(local_reply_min_correlation=0.1), "the criterion is not"),
    (lambda doc: doc["threshold"].update(load_fraction=0.5), "the idle threshold is not"),
    (lambda doc: doc.update(kind="measurement"), "kind 'measurement'"),
    (lambda doc: doc.update(note="a measurement"), "must say it is not a latency measurement"),
    (lambda doc: doc["summary"]["utterances"]["question"].update(first_audible_median=0.1),
     "the summary does not match"),
    (lambda doc: doc.update(utterances={"question": "x"}), "the utterances are not"),
    (lambda doc: doc.update(schema="v0"), "schema 'v0'"),
])
def test_each_mutation_fails(tmp_path, mutation, expected):
    problems = export(tmp_path, mutate=mutation)
    assert problems, "the mutation passed"
    assert any(expected in p for p in problems), problems


def test_the_markdown_and_readme_are_checked(tmp_path):
    assert any("no row for run" in p for p in export(
        tmp_path, mutate_md=lambda md: "\n".join(ln for ln in md.splitlines() if f"{STAMP}-local-test-long-r2" not in ln)))
    assert any("no row for utterance smalltalk" in p for p in export(
        tmp_path, mutate_md=lambda md: md.replace("| smalltalk |", "| small |")))
    assert any("not a latency measurement" in p for p in export(
        tmp_path, mutate_md=lambda md: md.replace("**Not a latency measurement**", "A measurement")))
    assert any("does not link" in p for p in export(tmp_path, readme=False))


def test_the_bench_rejects_unisolated_or_failed_runs():
    t = bb.guard.IdleThreshold()
    good = run("local-test", "question", 1)
    assert bb.run_reasons(t, "functional", good) == []
    assert bb.run_reasons(t, "measurement", run("chatgpt", "question", 1, load=BUSY))
    assert bb.run_reasons(t, "functional", run("local-test", "question", 1, load=BUSY)) == []
    bad = copy.deepcopy(good)
    bad["evidence"]["microphone_labels"] = []
    assert any("microphone" in r for r in bb.run_reasons(t, "functional", bad))
    assert bb.kind_of("local-test") == "functional"
    assert bb.kind_of("local-test", any_load=True) == "functional"
    assert all(bb.kind_of(s) == "measurement" for s in ("chatgpt", "gemini", "grok"))
    assert all(bb.kind_of(s, any_load=True) == "diagnostic" for s in ("chatgpt", "gemini", "grok"))
    # A diagnostic run is not rejected for load, a measurement run is.
    assert bb.run_reasons(t, "diagnostic", run("grok", "question", 1, load=BUSY, any_load=True)) == []


def test_compact_keeps_what_the_checker_needs():
    report = {
        "ok": True, "problems": [], "input": {"speech_s": 1.5},
        "stages": {k: T0 + i for i, k in enumerate(bb.STAGE_KEYS)}, "from_true_end": {"reply_first_audible": 1.0},
        "reply": {"audible_s": 2.0, "match": {"correlation": 0.99}, "sources": [{"kind": "webaudio"}]},
        "transcript": {"user": "u", "assistant": "a"}, "controls_verification": {"status": "verified"},
        "login": "authenticated", "profile_source": {"kind": "managed", "store": "root"},
        "evidence": {"microphone_labels": ["Fake Default Audio Input"], "no_real_audio_device": True,
                     "args": ["--mute-audio"], "recorder": "worklet", "headless": True,
                     "audio_devices": {"processes": {"available": True, "samples": 12,
                                                     "running": [{"command": "/usr/bin/afplay"}]}}},
    }
    c = bb.compact(report)
    assert c["speech_s"] == 1.5 and c["reply_match"] == {"correlation": 0.99}
    assert c["login"] == "authenticated"
    assert c["profile_source"] == {"kind": "managed", "store": "root"}
    assert c["evidence"]["audio_process_samples"] == 12
    assert c["evidence"]["host_audio_processes"] == ["/usr/bin/afplay"]
    assert set(c["stages"]) == set(bb.STAGE_KEYS)
